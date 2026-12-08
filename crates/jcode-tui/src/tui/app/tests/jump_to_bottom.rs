// "Jump to bottom" pill + scroll_to_bottom hotkey.

fn assert_cell_capture_keeps_live_pill_clickable(command: &str) {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

    let _env_lock = crate::storage::lock_test_env();
    let _render_lock = scroll_render_test_lock();
    let (mut app, _terminal, screen) = jump_to_bottom_scrolled_up_app();
    let (column, row) = find_on_screen(&screen, "Jump to bottom").unwrap();
    let layout = format!("{:?}", crate::tui::ui::last_layout_snapshot());
    let scroll = app.scroll_offset;
    let output = app.handle_debug_command(command);
    let cells: serde_json::Value = serde_json::from_str(&output)
        .unwrap_or_else(|error| panic!("capture failed: {error}: {output}"));
    assert_eq!(cells["rows"].as_array().unwrap().len() as u64, cells["height"].as_u64().unwrap());
    if command == "cells:80x24" {
        assert_eq!(cells["width"], 80);
        assert_eq!(cells["height"], 24);
    } else {
        assert!(output.contains("All checks passed"), "synthetic capture lost its own rendered content");
    }
    assert_eq!(app.scroll_offset, scroll);
    assert!(app.auto_scroll_paused);
    // Click the original visible pill immediately, without another live draw.
    for kind in [MouseEventKind::Down(MouseButton::Left), MouseEventKind::Up(MouseButton::Left)] {
        app.handle_mouse_event(MouseEvent {
            kind,
            column: column + 3,
            row,
            modifiers: KeyModifiers::NONE,
        });
    }
    assert_eq!(app.scroll_offset, 0, "{command} changed the live pill's click target");
    assert!(!app.auto_scroll_paused);
    assert!(app.copy_selection_anchor.is_none());
    assert_eq!(format!("{:?}", crate::tui::ui::last_layout_snapshot()), layout);
}

#[test]
fn synthetic_cells_capture_keeps_live_pill_clickable() {
    assert_cell_capture_keeps_live_pill_clickable("cells:synthetic");
}

#[test]
fn resized_cells_capture_keeps_live_pill_clickable() {
    assert_cell_capture_keeps_live_pill_clickable("cells:80x24");
}

/// Render a long transcript, scroll well away from the bottom, and return the
/// app, terminal, and the rendered screen text.
fn jump_to_bottom_scrolled_up_app() -> (
    App,
    ratatui::Terminal<ratatui::backend::TestBackend>,
    String,
) {
    let (mut app, mut terminal) = create_scroll_test_app(100, 30, 0, 60);
    render_and_snap(&app, &mut terminal);
    app.scroll_up(20);
    assert!(
        app.auto_scroll_paused,
        "scrolling up should pause auto-follow"
    );
    let screen = render_and_snap(&app, &mut terminal);
    (app, terminal, screen)
}

/// Locate the screen cell (column, row) of the first occurrence of `needle`.
fn find_on_screen(screen: &str, needle: &str) -> Option<(u16, u16)> {
    screen.lines().enumerate().find_map(|(row, line)| {
        line.find(needle).map(|byte_idx| {
            let col = unicode_width::UnicodeWidthStr::width(&line[..byte_idx]);
            (col as u16, row as u16)
        })
    })
}

#[test]
fn jump_to_bottom_pill_shows_key_when_scrolled_up_and_hides_at_bottom() {
    // The config test below swaps JCODE_HOME, which reloads the keybindings.
    let _env_lock = crate::storage::lock_test_env();
    let _render_lock = scroll_render_test_lock();
    let (mut app, mut terminal, screen) = jump_to_bottom_scrolled_up_app();
    let label = app
        .scroll_keys
        .to_bottom_label()
        .expect("scroll_to_bottom has a default binding");
    let expected = format!("Jump to bottom ({label}) ↓");
    assert!(
        screen.contains(&expected),
        "scrolled-up frame should show the pill `{expected}`:\n{screen}"
    );
    // Rounded box around the pill.
    assert!(screen.contains('╭') && screen.contains('╰'), "{screen}");

    app.handle_key(KeyCode::Char('l'), KeyModifiers::CONTROL)
        .unwrap();
    render_and_snap(&app, &mut terminal);
    assert!(app.terminal_clear_collapsed());
    assert!(
        crate::tui::ui::viewport::jump_to_bottom_area().is_none(),
        "hidden chat has no pill target"
    );
    app.scroll_up(20);
    render_and_snap(&app, &mut terminal);
    assert!(crate::tui::ui::viewport::jump_to_bottom_area().is_some());

    app.follow_chat_bottom();
    let bottom = render_and_snap(&app, &mut terminal);
    assert!(
        !bottom.contains("Jump to bottom"),
        "pill must not render at the bottom:\n{bottom}"
    );
    assert!(crate::tui::ui::viewport::jump_to_bottom_area().is_none());
}

#[test]
fn jump_to_bottom_pill_is_hidden_at_tiny_heights() {
    // The config test below swaps JCODE_HOME, which reloads the keybindings.
    let _env_lock = crate::storage::lock_test_env();
    let _render_lock = scroll_render_test_lock();
    let (mut app, mut terminal) = create_scroll_test_app(100, 9, 0, 60);
    render_and_snap(&app, &mut terminal);
    app.scroll_up(20);
    let screen = render_and_snap(&app, &mut terminal);
    assert!(!screen.contains("Jump to bottom"), "{screen}");
}

#[test]
fn scroll_to_bottom_key_follows_chat_bottom_and_clears_bookmark() {
    // The config test below swaps JCODE_HOME, which reloads the keybindings.
    let _env_lock = crate::storage::lock_test_env();
    let _render_lock = scroll_render_test_lock();
    let (mut app, _terminal, _screen) = jump_to_bottom_scrolled_up_app();
    app.scroll_bookmark = Some(7);

    app.handle_key(KeyCode::End, KeyModifiers::CONTROL).unwrap();

    assert_eq!(app.scroll_offset, 0, "Ctrl+End should jump to the bottom");
    assert!(
        !app.auto_scroll_paused,
        "Ctrl+End should resume auto-follow"
    );
    assert_eq!(app.scroll_bookmark, None, "Ctrl+End clears the bookmark");
}

#[test]
fn scroll_to_bottom_key_works_in_remote_mode() {
    // The config test below swaps JCODE_HOME, which reloads the keybindings.
    let _env_lock = crate::storage::lock_test_env();
    let _render_lock = scroll_render_test_lock();
    let (mut app, _terminal, _screen) = jump_to_bottom_scrolled_up_app();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _guard = rt.enter();
    let mut remote = crate::tui::backend::RemoteConnection::dummy();

    rt.block_on(app.handle_remote_key(KeyCode::End, KeyModifiers::CONTROL, &mut remote))
        .unwrap();

    assert_eq!(app.scroll_offset, 0);
    assert!(!app.auto_scroll_paused);
}

#[test]
fn clicking_jump_to_bottom_pill_jumps_to_bottom() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

    // The config test below swaps JCODE_HOME, which reloads the keybindings.
    let _env_lock = crate::storage::lock_test_env();
    let _render_lock = scroll_render_test_lock();
    let (mut app, _terminal, screen) = jump_to_bottom_scrolled_up_app();
    let (col, row) = find_on_screen(&screen, "Jump to bottom")
        .unwrap_or_else(|| panic!("pill not rendered:\n{screen}"));

    app.handle_mouse_event(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: col + 3,
        row,
        modifiers: KeyModifiers::NONE,
    });

    assert_eq!(app.scroll_offset, 0, "clicking the pill jumps to bottom");
    assert!(!app.auto_scroll_paused);
    assert!(
        app.copy_selection_anchor.is_none(),
        "a click on the pill must not start a text selection"
    );
}

#[test]
fn jump_to_bottom_click_does_not_open_link_on_release() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use std::sync::Arc;

    let _env_lock = crate::storage::lock_test_env();
    let _render_lock = scroll_render_test_lock();
    let repository = tempfile::tempdir().unwrap();
    std::fs::create_dir(repository.path().join("docs")).unwrap();
    std::fs::write(repository.path().join("docs/guide.md"), "# Guide\n").unwrap();
    for redraw in [false, true] {
        let (mut app, mut terminal, screen) = jump_to_bottom_scrolled_up_app();
        app.session.working_dir = Some(repository.path().to_string_lossy().into_owned());
        let (column, row) = find_on_screen(&screen, "Jump to bottom").unwrap();
        let record_link = || {
            crate::tui::ui::record_copy_viewport_snapshot(
                Arc::new(vec!["guide".into()]),
                Arc::new(vec![0]),
                Arc::new(vec!["[guide](docs/guide.md)".into()]),
                Arc::new(vec![crate::tui::ui::WrappedLineMap {
                    raw_line: 0,
                    start_col: 0,
                    end_col: 5,
                }]),
                0,
                1,
                Rect::new(column, row, 10, 1),
                &[0],
            );
        };
        let mouse = |kind| MouseEvent {
            kind,
            column: column + 2,
            row,
            modifiers: KeyModifiers::NONE,
        };
        record_link();
        app.handle_mouse_event(mouse(MouseEventKind::Down(MouseButton::Left)));
        if redraw {
            render_and_snap(&app, &mut terminal);
            record_link();
        }
        app.handle_mouse_event(mouse(MouseEventKind::Drag(MouseButton::Left)));
        app.handle_mouse_event(mouse(MouseEventKind::Up(MouseButton::Left)));
        assert!(app.side_panel.focused_page().is_none(), "redraw={redraw}");
        app.handle_mouse_event(mouse(MouseEventKind::Down(MouseButton::Left)));
        app.handle_mouse_event(mouse(MouseEventKind::Up(MouseButton::Left)));
        assert_eq!(app.side_panel.focused_page().unwrap().title, "guide.md");
    }
}

#[test]
fn jump_to_bottom_cancels_queued_chat_scrolling() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

    let _env_lock = crate::storage::lock_test_env();
    let _render_lock = scroll_render_test_lock();
    for use_key in [false, true] {
        let (mut app, _terminal, screen) = jump_to_bottom_scrolled_up_app();
        app.enqueue_native_scroll(super::MouseScrollTarget::Chat, -20);
        assert!(app.mouse_scroll_queue < 0);
        if use_key {
            app.handle_key(KeyCode::End, KeyModifiers::CONTROL).unwrap();
        } else {
            let (column, row) = find_on_screen(&screen, "Jump to bottom").unwrap();
            app.handle_mouse_event(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: column + 2,
                row,
                modifiers: KeyModifiers::NONE,
            });
        }
        app.progress_mouse_scroll_animation();
        assert!(!app.auto_scroll_paused, "use_key={use_key}");
        assert_eq!(app.scroll_offset, 0);
        assert_eq!(app.mouse_scroll_queue, 0);

        app.mouse_scroll_target = Some(super::MouseScrollTarget::SidePane);
        app.mouse_scroll_queue = 3;
        app.jump_to_chat_bottom();
        assert_eq!(app.mouse_scroll_queue, 3, "preserve side-pane scrolling");
    }
}

#[test]
fn clicking_outside_jump_to_bottom_pill_does_not_jump() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

    // The config test below swaps JCODE_HOME, which reloads the keybindings.
    let _env_lock = crate::storage::lock_test_env();
    let _render_lock = scroll_render_test_lock();
    let (mut app, _terminal, screen) = jump_to_bottom_scrolled_up_app();
    assert!(screen.contains("Jump to bottom"), "{screen}");
    let before = app.scroll_offset;

    app.handle_mouse_event(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 1,
        row: 2,
        modifiers: KeyModifiers::NONE,
    });

    assert_eq!(app.scroll_offset, before);
    assert!(app.auto_scroll_paused);
}

#[test]
fn scroll_to_bottom_keybinding_is_read_from_config() {
    with_temp_jcode_home(|| {
        let path = crate::config::Config::path().unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "[keybindings]\nscroll_to_bottom = \"alt+z, ctrl+shift+end\"\n",
        )
        .unwrap();
        crate::config::invalidate_config_cache();
        let app = create_test_app();
        let keys = app.scroll_keys.clone();
        assert!(keys.is_to_bottom(KeyCode::Char('z'), KeyModifiers::ALT));
        assert!(keys.is_to_bottom(KeyCode::End, KeyModifiers::CONTROL | KeyModifiers::SHIFT));
        assert!(!keys.is_to_bottom(KeyCode::End, KeyModifiers::CONTROL));
        assert!(!keys.is_to_bottom(KeyCode::Char('q'), KeyModifiers::ALT));
        assert_eq!(
            keys.to_bottom_label(),
            Some(format!("{}+Z", jcode_tui_core::keybind::alt_label()))
        );

        std::fs::write(&path, "[keybindings]\nscroll_to_bottom = \"\"\n").unwrap();
        crate::config::invalidate_config_cache();
        let keys = crate::tui::keybind::load_scroll_keys();
        assert!(keys.to_bottom.is_empty());
        assert!(keys.to_bottom_label().is_none());

        std::fs::write(
            &path,
            "[keybindings]\nscroll_to_bottom = \"not-a-keybinding\"\n",
        )
        .unwrap();
        crate::config::invalidate_config_cache();
        let keys = crate::tui::keybind::load_scroll_keys();
        assert!(keys.is_to_bottom(KeyCode::End, KeyModifiers::CONTROL));
    });
}

#[test]
fn scroll_to_bottom_default_binds_ctrl_end_and_alt_q() {
    let _env_lock = crate::storage::lock_test_env();
    let keys = crate::tui::keybind::load_scroll_keys();
    assert!(keys.is_to_bottom(KeyCode::End, KeyModifiers::CONTROL));
    assert!(keys.is_to_bottom(KeyCode::Char('q'), KeyModifiers::ALT));
    assert_eq!(keys.to_bottom_label().as_deref(), Some("Ctrl+End"));
    // Ctrl+G stays the two-way bookmark.
    assert!(!keys.is_to_bottom(KeyCode::Char('g'), KeyModifiers::CONTROL));
    assert!(keys.is_bookmark(KeyCode::Char('g'), KeyModifiers::CONTROL));
}

fn assert_alt_q_jumps_with_pane_focus(remote_mode: bool, diagram: bool) {
    let _env_lock = crate::storage::lock_test_env();
    let _render_lock = scroll_render_test_lock();
    let (mut app, _terminal, _screen) = jump_to_bottom_scrolled_up_app();
    if diagram {
        app.diagram_mode = crate::config::DiagramDisplayMode::Pinned;
        app.diagram_pane_enabled = true;
        crate::tui::mermaid::register_active_diagram(0x2379, 100, 80, None);
        app.diagram_focus = true;
        assert!(app.diagram_available());
    } else {
        app.diff_mode = crate::config::DiffDisplayMode::File;
        app.display_edit_tool_message_count = 1;
        app.diff_pane_focus = true;
        assert!(app.diff_pane_visible());
    }
    app.input = "keep this draft".into();
    app.cursor_pos = app.input.len();
    app.scroll_bookmark = Some(7);
    app.enqueue_native_scroll(super::MouseScrollTarget::Chat, -20);
    if remote_mode {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let mut connection = crate::tui::backend::RemoteConnection::dummy();
        rt.block_on(app.handle_remote_key(KeyCode::Char('q'), KeyModifiers::ALT, &mut connection))
            .unwrap();
    } else {
        app.handle_key(KeyCode::Char('q'), KeyModifiers::ALT)
            .unwrap();
    }
    assert_eq!(
        app.scroll_offset, 0,
        "remote={remote_mode}, diagram={diagram}"
    );
    assert!(!app.auto_scroll_paused);
    assert_eq!(app.scroll_bookmark, None);
    assert_eq!(app.mouse_scroll_queue, 0);
    assert_eq!(app.input, "keep this draft");
    assert_eq!(
        (app.diagram_focus, app.diff_pane_focus),
        (diagram, !diagram)
    );
    crate::tui::mermaid::clear_active_diagrams();
}

#[test]
fn scroll_to_bottom_alt_q_overrides_local_side_pane_focus() {
    assert_alt_q_jumps_with_pane_focus(false, false);
}

#[test]
fn scroll_to_bottom_alt_q_overrides_local_diagram_focus() {
    assert_alt_q_jumps_with_pane_focus(false, true);
}

#[test]
fn scroll_to_bottom_alt_q_overrides_remote_side_pane_focus() {
    assert_alt_q_jumps_with_pane_focus(true, false);
}

#[test]
fn scroll_to_bottom_alt_q_overrides_remote_diagram_focus() {
    assert_alt_q_jumps_with_pane_focus(true, true);
}

#[test]
fn scroll_to_bottom_alt_q_preserves_local_and_remote_modal_precedence() {
    let _env_lock = crate::storage::lock_test_env();
    let _render_lock = scroll_render_test_lock();
    for remote_mode in [false, true] {
        let (mut app, _terminal, _screen) = jump_to_bottom_scrolled_up_app();
        let before = app.scroll_offset;
        app.diff_pane_focus = true;
        app.help_scroll = Some(0);
        if remote_mode {
            let rt = tokio::runtime::Runtime::new().unwrap();
            let _guard = rt.enter();
            let mut connection = crate::tui::backend::RemoteConnection::dummy();
            rt.block_on(app.handle_remote_key(
                KeyCode::Char('q'),
                KeyModifiers::ALT,
                &mut connection,
            ))
            .unwrap();
        } else {
            app.handle_key(KeyCode::Char('q'), KeyModifiers::ALT)
                .unwrap();
        }
        assert!(
            app.help_scroll.is_none(),
            "help owns q: remote={remote_mode}"
        );
        assert_eq!(app.scroll_offset, before);
        assert!(app.auto_scroll_paused);
    }
}
