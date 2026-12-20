#[test]
fn test_handle_key_cursor_movement() {
    let mut app = create_test_app();

    app.handle_key(KeyCode::Char('a'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('b'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('c'), KeyModifiers::empty())
        .unwrap();

    assert_eq!(app.cursor_pos(), 3);

    app.handle_key(KeyCode::Left, KeyModifiers::empty())
        .unwrap();
    assert_eq!(app.cursor_pos(), 2);

    app.handle_key(KeyCode::Home, KeyModifiers::empty())
        .unwrap();
    assert_eq!(app.cursor_pos(), 0);

    app.handle_key(KeyCode::End, KeyModifiers::empty()).unwrap();
    assert_eq!(app.cursor_pos(), 3);
}

#[test]
fn test_handle_key_ctrl_word_movement_and_delete() {
    let mut app = create_test_app();
    app.set_input_for_test("hello world again");

    app.handle_key(KeyCode::Left, KeyModifiers::CONTROL)
        .unwrap();
    assert_eq!(app.cursor_pos(), "hello world ".len());

    app.handle_key(KeyCode::Left, KeyModifiers::CONTROL)
        .unwrap();
    assert_eq!(app.cursor_pos(), "hello ".len());

    app.handle_key(KeyCode::Right, KeyModifiers::CONTROL)
        .unwrap();
    assert_eq!(app.cursor_pos(), "hello world ".len());

    app.handle_key(KeyCode::Backspace, KeyModifiers::CONTROL)
        .unwrap();
    assert_eq!(app.input(), "hello again");
    assert_eq!(app.cursor_pos(), "hello ".len());
}

#[test]
fn test_handle_key_ctrl_alt_hl_word_movement() {
    let mut app = create_test_app();
    app.set_input_for_test("hello world again");
    let ctrl_alt = KeyModifiers::CONTROL | KeyModifiers::ALT;

    app.handle_key(KeyCode::Char('h'), ctrl_alt).unwrap();
    assert_eq!(app.cursor_pos(), "hello world ".len());

    app.handle_key(KeyCode::Char('h'), ctrl_alt).unwrap();
    assert_eq!(app.cursor_pos(), "hello ".len());

    app.handle_key(KeyCode::Char('l'), ctrl_alt).unwrap();
    assert_eq!(app.cursor_pos(), "hello world ".len());

    app.handle_key(KeyCode::Char('l'), ctrl_alt).unwrap();
    assert_eq!(app.cursor_pos(), "hello world again".len());
}

#[test]
fn test_handle_key_ctrl_backspace_csi_u_char_fallback_deletes_word() {
    let mut app = create_test_app();
    app.set_input_for_test("hello world again");

    app.handle_key(KeyCode::Char('\u{8}'), KeyModifiers::CONTROL)
        .unwrap();

    assert_eq!(app.input(), "hello world ");
    assert_eq!(app.cursor_pos(), "hello world ".len());
}

#[test]
fn test_handle_key_super_backspace_deletes_previous_word() {
    let mut app = create_test_app();
    app.set_input_for_test("hello world again");

    app.handle_key(KeyCode::Left, KeyModifiers::CONTROL)
        .unwrap();
    app.handle_key(KeyCode::Backspace, KeyModifiers::SUPER)
        .unwrap();

    // Cmd+Backspace deletes the previous word, leaving the cursor at the new boundary.
    assert_eq!(app.input(), "hello again");
    assert_eq!(app.cursor_pos(), "hello ".len());
}

#[test]
fn test_handle_key_super_delete_aliases_delete_previous_word() {
    for code in [KeyCode::Delete, KeyCode::Char('\u{7f}')] {
        let mut app = create_test_app();
        app.set_input_for_test("hello world again");

        app.handle_key(KeyCode::Left, KeyModifiers::CONTROL)
            .unwrap();
        app.handle_key(code, KeyModifiers::SUPER).unwrap();

        assert_eq!(app.input(), "hello again");
        assert_eq!(app.cursor_pos(), "hello ".len());
    }
}

#[test]
fn test_handle_key_alt_delete_aliases_delete_previous_word() {
    for code in [KeyCode::Backspace, KeyCode::Delete, KeyCode::Char('\u{7f}')] {
        let mut app = create_test_app();
        app.set_input_for_test("hello world again");

        app.handle_key(KeyCode::Left, KeyModifiers::CONTROL)
            .unwrap();
        app.handle_key(code, KeyModifiers::ALT).unwrap();

        assert_eq!(app.input(), "hello again");
        assert_eq!(app.cursor_pos(), "hello ".len());
    }
}

#[test]
fn test_remote_super_backspace_deletes_previous_word() {
    let mut app = create_test_app();
    app.set_input_for_test("hello world again");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    app.handle_key(KeyCode::Left, KeyModifiers::CONTROL)
        .unwrap();
    rt.block_on(app.handle_remote_key(KeyCode::Backspace, KeyModifiers::SUPER, &mut remote))
        .unwrap();

    assert_eq!(app.input(), "hello again");
    assert_eq!(app.cursor_pos(), "hello ".len());
}

#[test]
fn test_handle_key_ctrl_k_deletes_to_end() {
    let mut app = create_test_app();
    app.set_input_for_test("hello world again");

    app.handle_key(KeyCode::Left, KeyModifiers::CONTROL)
        .unwrap();
    app.handle_key(KeyCode::Char('k'), KeyModifiers::CONTROL)
        .unwrap();

    assert_eq!(app.input(), "hello world ");
    assert_eq!(app.cursor_pos(), "hello world ".len());
}

#[test]
fn test_handle_key_super_left_right_move_to_edges() {
    let mut app = create_test_app();
    app.set_input_for_test("hello world");

    if cfg!(target_os = "macos") {
        // On macOS, Cmd+Left/Right default to effort cycling, so the cursor
        // must NOT move; Home/End still jump to the edges.
        let before = app.cursor_pos();
        app.handle_key(KeyCode::Left, KeyModifiers::SUPER).unwrap();
        assert_eq!(app.cursor_pos(), before);

        app.handle_key(KeyCode::Home, KeyModifiers::empty())
            .unwrap();
        assert_eq!(app.cursor_pos(), 0);

        app.handle_key(KeyCode::End, KeyModifiers::empty()).unwrap();
        assert_eq!(app.cursor_pos(), "hello world".len());
    } else {
        app.handle_key(KeyCode::Left, KeyModifiers::SUPER).unwrap();
        assert_eq!(app.cursor_pos(), 0);

        app.handle_key(KeyCode::Right, KeyModifiers::SUPER).unwrap();
        assert_eq!(app.cursor_pos(), "hello world".len());
    }
}

#[test]
fn test_handle_key_alt_left_right_move_by_word() {
    // On non-macOS platforms Alt+Left/Right default to effort cycling, so the
    // word-move behavior only applies where Cmd+Left/Right own effort cycling.
    if !cfg!(target_os = "macos") {
        return;
    }
    let mut app = create_test_app();
    app.set_input_for_test("hello world");

    app.handle_key(KeyCode::Left, KeyModifiers::ALT).unwrap();
    assert_eq!(app.cursor_pos(), "hello ".len());

    app.handle_key(KeyCode::Left, KeyModifiers::ALT).unwrap();
    assert_eq!(app.cursor_pos(), 0);

    // Forward lands at the start of the next word, matching Alt+F.
    app.handle_key(KeyCode::Right, KeyModifiers::ALT).unwrap();
    assert_eq!(app.cursor_pos(), "hello ".len());

    app.handle_key(KeyCode::Right, KeyModifiers::ALT).unwrap();
    assert_eq!(app.cursor_pos(), "hello world".len());
}

#[test]
fn test_handle_key_super_z_undoes_input_change() {
    let mut app = create_test_app();

    app.handle_key(KeyCode::Char('a'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('b'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('z'), KeyModifiers::SUPER)
        .unwrap();

    assert_eq!(app.input(), "");
    assert_eq!(app.cursor_pos(), 0);
}

#[test]
fn test_korean_typing_undo_groups_contiguous_syllables() {
    let mut app = create_test_app();
    for syllable in ['가', '나', '다'] {
        app.handle_key(KeyCode::Char(syllable), KeyModifiers::empty())
            .unwrap();
    }
    assert_eq!(app.input(), "가나다");
    app.handle_key(KeyCode::Char('z'), KeyModifiers::SUPER)
        .unwrap();
    assert_eq!(app.input(), "");
    assert_eq!(app.cursor_pos(), 0);

    input::handle_text_input(&mut app, "가");
    input::handle_text_input(&mut app, "나다");
    assert_eq!(app.input(), "가나다");
    app.handle_key(KeyCode::Char('z'), KeyModifiers::SUPER)
        .unwrap();
    assert_eq!(app.input(), "");
}

#[test]
fn test_typing_undo_preserves_space_and_cursor_edit_boundaries() {
    let mut app = create_test_app();
    for c in ['가', '나', ' ', '다'] {
        app.handle_key(KeyCode::Char(c), KeyModifiers::empty())
            .unwrap();
    }
    app.handle_key(KeyCode::Char('z'), KeyModifiers::SUPER)
        .unwrap();
    assert_eq!(app.input(), "가나 ");
    app.handle_key(KeyCode::Char('z'), KeyModifiers::SUPER)
        .unwrap();
    assert_eq!(app.input(), "가나");
    app.handle_key(KeyCode::Left, KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('다'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('z'), KeyModifiers::SUPER)
        .unwrap();
    assert_eq!(app.input(), "가나");
}

#[test]
fn test_typing_undo_does_not_merge_paste_or_later_burst() {
    let mut app = create_test_app();
    app.handle_key(KeyCode::Char('가'), KeyModifiers::empty())
        .unwrap();
    input::insert_input_text(&mut app, "붙여넣기");
    app.handle_key(KeyCode::Char('나'), KeyModifiers::empty())
        .unwrap();
    app.undo_input_change();
    assert_eq!(app.input(), "가붙여넣기");
    app.undo_input_change();
    assert_eq!(app.input(), "가");

    app.input_typing_undo = Some((Instant::now() - Duration::from_secs(2), app.cursor_pos()));
    app.handle_key(KeyCode::Char('다'), KeyModifiers::empty())
        .unwrap();
    app.undo_input_change();
    assert_eq!(app.input(), "가");
}

#[test]
fn test_picker_swallowed_space_starts_new_typing_undo_step() {
    let mut app = create_test_app();
    for c in "/model".chars() {
        app.handle_key(KeyCode::Char(c), KeyModifiers::empty())
            .unwrap();
    }
    assert_eq!(app.input(), "/model ");
    app.handle_key(KeyCode::Char(' '), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('g'), KeyModifiers::empty())
        .unwrap();
    assert_eq!(app.input(), "/model g");
    app.undo_input_change();
    assert_eq!(app.input(), "/model ");
}

#[test]
fn test_handle_key_ctrl_h_does_not_insert_text() {
    let mut app = create_test_app();
    app.set_input_for_test("hello");

    app.handle_key(KeyCode::Char('h'), KeyModifiers::CONTROL)
        .unwrap();

    assert_eq!(app.input(), "hello");
    assert_eq!(app.cursor_pos(), "hello".len());
}

#[test]
fn test_handle_key_escape_clears_input() {
    let mut app = create_test_app();

    app.handle_key(KeyCode::Char('t'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('e'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('s'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('t'), KeyModifiers::empty())
        .unwrap();

    assert_eq!(app.input(), "test");

    app.handle_key(KeyCode::Esc, KeyModifiers::empty()).unwrap();

    assert!(app.input().is_empty());
    assert_eq!(app.cursor_pos(), 0);
    assert_eq!(
        app.status_notice(),
        Some("Input cleared - Ctrl+Z to restore".to_string())
    );
}

#[test]
fn test_handle_key_ctrl_z_restores_escaped_input() {
    let mut app = create_test_app();

    app.handle_key(KeyCode::Char('t'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('e'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('s'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('t'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Esc, KeyModifiers::empty()).unwrap();

    app.handle_key(KeyCode::Char('z'), KeyModifiers::CONTROL)
        .unwrap();

    assert_eq!(app.input(), "test");
    assert_eq!(app.cursor_pos(), 4);
    assert_eq!(app.status_notice(), Some("↶ Input restored".to_string()));
}

#[test]
fn test_handle_key_ctrl_z_undoes_typing() {
    let mut app = create_test_app();

    app.handle_key(KeyCode::Char('a'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('b'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('c'), KeyModifiers::empty())
        .unwrap();

    app.handle_key(KeyCode::Char('z'), KeyModifiers::CONTROL)
        .unwrap();
    assert_eq!(app.input(), "");
    assert_eq!(app.cursor_pos(), 0);

    app.handle_key(KeyCode::Char('z'), KeyModifiers::CONTROL)
        .unwrap();
    assert_eq!(app.input(), "");
    assert_eq!(app.cursor_pos(), 0);
}

#[test]
fn test_handle_key_ctrl_u_clears_input() {
    let mut app = create_test_app();

    app.handle_key(KeyCode::Char('t'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('e'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('s'), KeyModifiers::empty())
        .unwrap();
    app.handle_key(KeyCode::Char('t'), KeyModifiers::empty())
        .unwrap();

    app.handle_key(KeyCode::Char('u'), KeyModifiers::CONTROL)
        .unwrap();

    assert!(app.input().is_empty());
    assert_eq!(app.cursor_pos(), 0);
}
