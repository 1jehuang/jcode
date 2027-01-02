// Tests for copy-selection in the prompt composer (input box), issue #430:
// text being typed must be drag-selectable and copyable with the mouse, just
// like the transcript, without ever copying the prompt decoration.

/// Scan the rendered frame for screen cells that hit-test into the composer
/// (`Input`) pane, returning `(col, row, point)` triples.
fn input_pane_screen_points(
    width: u16,
    height: u16,
) -> Vec<(u16, u16, crate::tui::CopySelectionPoint)> {
    let mut points = Vec::new();
    for row in 0..height {
        for col in 0..width {
            if let Some(point) = crate::tui::ui::copy_point_from_screen(col, row)
                && point.pane == crate::tui::CopySelectionPane::Input
            {
                points.push((col, row, point));
            }
        }
    }
    points
}

#[test]
fn test_input_composer_held_edge_autoscrolls_both_directions() {
    let _render_lock = scroll_render_test_lock();
    for upward in [false, true] {
        for soft_wrap in [false, true] {
            let mut app = create_test_app();
            app.input = if soft_wrap {
                "界abc defghijklmnopqrstuvwxyz ".repeat(80)
            } else {
                (0..60)
                    .map(|n| format!("line {n:02} 界"))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            app.cursor_pos = if upward { app.input.len() } else { 0 };
            let caret = app.cursor_pos;
            let chat_scroll = app.scroll_offset();
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 24)).unwrap();
            render_and_snap(&app, &mut terminal);
            let points = input_pane_screen_points(40, 24);
            let start = if upward {
                points.last().unwrap()
            } else {
                points.first().unwrap()
            };
            let edge = if upward {
                points.first().unwrap()
            } else {
                points.last().unwrap()
            };
            let event = |kind, col, row| MouseEvent {
                kind,
                column: col,
                row,
                modifiers: KeyModifiers::empty(),
            };
            app.handle_copy_selection_mouse_with(
                event(MouseEventKind::Down(MouseButton::Left), start.0, start.1),
                |_| true,
            );
            app.handle_copy_selection_mouse_with(
                event(MouseEventKind::Drag(MouseButton::Left), edge.0, edge.1),
                |_| true,
            );
            assert!(
                crate::tui::TuiState::copy_selection_edge_autoscroll_active(&app),
                "first edge motion must arm continuous scrolling"
            );
            render_and_snap(&app, &mut terminal);
            let initial_endpoint = app.copy_selection_cursor.unwrap().abs_line;
            for _ in 0..crate::tui::ui::input_pane_line_count().unwrap() {
                if !app.progress_copy_selection_edge_autoscroll() {
                    break;
                }
                render_and_snap(&app, &mut terminal);
            }
            let endpoint = app.copy_selection_cursor.unwrap();
            let last = crate::tui::ui::input_pane_line_count().unwrap() - 1;
            assert_eq!(
                endpoint.abs_line,
                if upward { 0 } else { last },
                "upward={upward}, soft_wrap={soft_wrap}"
            );
            assert_ne!(
                endpoint.abs_line, initial_endpoint,
                "held pointer must extend past the old viewport"
            );
            assert_eq!(
                app.cursor_pos, caret,
                "selection must not move the editing caret"
            );
            assert_eq!(app.scroll_offset(), chat_scroll);
            let visible = input_pane_screen_points(40, 24);
            assert!(
                visible
                    .iter()
                    .any(|(_, _, p)| p.abs_line == endpoint.abs_line),
                "endpoint must actually be revealed"
            );
            let mut copied = String::new();
            app.handle_copy_selection_mouse_with(
                event(MouseEventKind::Up(MouseButton::Left), edge.0, edge.1),
                |text| {
                    copied = text.to_owned();
                    true
                },
            );
            assert_eq!(
                copied, app.input,
                "all originally invisible text must be copied without wrap artifacts"
            );
            assert!(!app.progress_copy_selection_edge_autoscroll());
            assert!(!crate::tui::TuiState::copy_selection_edge_autoscroll_active(&app));
        }
    }
}

#[test]
fn test_input_composer_edge_click_jitter_does_not_scroll() {
    let _render_lock = scroll_render_test_lock();
    let mut app = create_test_app();
    app.input = (0..60)
        .map(|n| format!("line {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.cursor_pos = app.input.len();
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    render_and_snap(&app, &mut terminal);
    let (col, row, point) = input_pane_screen_points(80, 24)[0];
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Drag(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle_mouse_event(MouseEvent {
            kind,
            column: col,
            row,
            modifiers: KeyModifiers::empty(),
        });
    }
    assert!(!app.copy_selection_dragging);
    assert!(!app.progress_copy_selection_edge_autoscroll());
    let expected = app
        .input
        .split_inclusive('\n')
        .take(point.abs_line)
        .map(str::len)
        .sum::<usize>();
    assert_eq!(
        app.cursor_pos, expected,
        "edge click must retain the existing caret mapping"
    );
}

#[test]
fn test_input_composer_drag_leaves_edge_reverses_and_cancels() {
    let _render_lock = scroll_render_test_lock();
    let mut app = create_test_app();
    app.input = (0..60)
        .map(|n| format!("line {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    app.cursor_pos = 0;
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
    render_and_snap(&app, &mut terminal);
    let points = input_pane_screen_points(80, 24);
    let first = points.first().unwrap();
    let last = points.last().unwrap();
    let event = |kind, col, row| MouseEvent {
        kind,
        column: col,
        row,
        modifiers: KeyModifiers::empty(),
    };
    app.handle_copy_selection_mouse_with(
        event(MouseEventKind::Down(MouseButton::Left), first.0, first.1),
        |_| true,
    );
    // A single motion can overshoot the pane entirely.
    app.handle_copy_selection_mouse_with(
        event(MouseEventKind::Drag(MouseButton::Left), last.0, last.1 + 1),
        |_| true,
    );
    render_and_snap(&app, &mut terminal);
    assert!(app.progress_copy_selection_edge_autoscroll());
    render_and_snap(&app, &mut terminal);
    let before = app.input_selection_scroll.unwrap();
    assert!(before > 0);
    let middle = (first.1 + last.1) / 2;
    app.handle_copy_selection_mouse_with(
        event(MouseEventKind::Drag(MouseButton::Left), first.0, middle),
        |_| true,
    );
    assert!(!app.progress_copy_selection_edge_autoscroll());
    render_and_snap(&app, &mut terminal);
    assert_eq!(
        app.input_selection_scroll,
        Some(before),
        "leaving the edge must freeze the drag viewport"
    );
    app.handle_copy_selection_mouse_with(
        event(MouseEventKind::Drag(MouseButton::Left), first.0, first.1),
        |_| true,
    );
    render_and_snap(&app, &mut terminal);
    assert!(
        app.input_selection_scroll.unwrap() < before,
        "reversal must scroll upward"
    );
    app.exit_copy_selection_mode();
    assert_eq!(app.input_selection_scroll, None);
    assert!(!app.progress_copy_selection_edge_autoscroll());
    assert_eq!(app.cursor_pos, 0);
}

fn drag_copy(app: &mut App, start: (u16, u16), end: (u16, u16)) -> String {
    let copied = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let copied_for_closure = copied.clone();
    app.handle_copy_selection_mouse_with(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: start.0,
            row: start.1,
            modifiers: KeyModifiers::empty(),
        },
        |_| true,
    );
    app.handle_copy_selection_mouse_with(
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: end.0,
            row: end.1,
            modifiers: KeyModifiers::empty(),
        },
        |_| true,
    );
    app.handle_copy_selection_mouse_with(
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: end.0,
            row: end.1,
            modifiers: KeyModifiers::empty(),
        },
        |text| {
            *copied_for_closure.lock().unwrap() = text.to_string();
            true
        },
    );

    copied.lock().unwrap().clone()
}

#[test]
fn test_input_composer_drag_selects_and_copies_typed_text() {
    let _render_lock = scroll_render_test_lock();
    let mut app = create_test_app();
    app.input = "select this draft".to_string();
    app.cursor_pos = app.input.len();

    let backend = ratatui::backend::TestBackend::new(80, 24);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create test terminal");
    render_and_snap(&app, &mut terminal);

    // The composer registers a copy snapshot of the typed text (no prompt).
    assert_eq!(
        crate::tui::ui::input_pane_line_text(0).as_deref(),
        Some("select this draft")
    );
    assert_eq!(crate::tui::ui::input_pane_line_count(), Some(1));

    let points = input_pane_screen_points(80, 24);
    assert!(
        !points.is_empty(),
        "composer must be hit-testable for copy selection"
    );
    let start = points
        .iter()
        .find(|(_, _, p)| p.abs_line == 0 && p.column == 0)
        .map(|(c, r, _)| (*c, *r))
        .expect("screen cell for text start");
    let end = points
        .iter()
        .filter(|(_, _, p)| p.abs_line == 0)
        .max_by_key(|(_, _, p)| p.column)
        .map(|(c, r, _)| (*c, *r))
        .expect("screen cell for text end");

    let copied = drag_copy(&mut app, start, end);
    assert_eq!(copied, "select this draft");
    assert_eq!(
        app.status_notice(),
        Some("Copied selection · highlight remains visible".to_string())
    );
    // The highlight stays visible after copying (c7afd6620), but the drag ends.
    assert!(!app.copy_selection_mode);
    assert!(!app.copy_selection_dragging);
    assert!(app.copy_selection_anchor.is_some());
    assert!(app.copy_selection_cursor.is_some());
}

#[test]
fn test_input_composer_selection_never_includes_prompt_prefix() {
    let _render_lock = scroll_render_test_lock();
    let mut app = create_test_app();
    app.input = "no prompt here".to_string();
    app.cursor_pos = app.input.len();

    let backend = ratatui::backend::TestBackend::new(80, 24);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create test terminal");
    let rendered = render_and_snap(&app, &mut terminal);
    // Sanity: the prompt decoration is actually on screen ("1>" for the first prompt).
    assert!(rendered.contains("1>"), "expected prompt prefix on screen");

    let points = input_pane_screen_points(80, 24);
    let row = points.first().map(|(_, r, _)| *r).expect("composer row");

    // Start the drag on the far-left edge of the composer row: on the prompt
    // decoration itself. The selection must clamp to the typed text.
    let end = points
        .iter()
        .filter(|(_, _, p)| p.abs_line == 0)
        .max_by_key(|(_, _, p)| p.column)
        .map(|(c, r, _)| (*c, *r))
        .expect("screen cell for text end");
    let copied = drag_copy(&mut app, (0, row), end);
    assert_eq!(copied, "no prompt here");
    assert!(
        !copied.contains('>'),
        "prompt decoration must never be copied, got {copied:?}"
    );
}

#[test]
fn test_input_composer_multiline_selection_preserves_newlines() {
    let _render_lock = scroll_render_test_lock();
    let mut app = create_test_app();
    app.input = "alpha one\nbeta two".to_string();
    app.cursor_pos = app.input.len();

    let backend = ratatui::backend::TestBackend::new(80, 24);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create test terminal");
    render_and_snap(&app, &mut terminal);

    assert_eq!(crate::tui::ui::input_pane_line_count(), Some(2));
    assert_eq!(
        crate::tui::ui::input_pane_line_text(0).as_deref(),
        Some("alpha one")
    );
    assert_eq!(
        crate::tui::ui::input_pane_line_text(1).as_deref(),
        Some("beta two")
    );

    let points = input_pane_screen_points(80, 24);
    let start = points
        .iter()
        .find(|(_, _, p)| p.abs_line == 0 && p.column == 0)
        .map(|(c, r, _)| (*c, *r))
        .expect("screen cell for first line start");
    let end = points
        .iter()
        .filter(|(_, _, p)| p.abs_line == 1)
        .max_by_key(|(_, _, p)| p.column)
        .map(|(c, r, _)| (*c, *r))
        .expect("screen cell for second line end");

    let copied = drag_copy(&mut app, start, end);
    assert_eq!(copied, "alpha one\nbeta two");
}

#[test]
fn test_input_composer_soft_wrapped_selection_copies_unwrapped_text() {
    let _render_lock = scroll_render_test_lock();
    let mut app = create_test_app();
    // Narrow terminal so this single logical line soft-wraps across rows.
    let text = "abcdefghij klmnopqrst uvwxyz0123456789";
    app.input = text.to_string();
    app.cursor_pos = app.input.len();

    let backend = ratatui::backend::TestBackend::new(30, 20);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create test terminal");
    render_and_snap(&app, &mut terminal);

    let wrapped_rows = crate::tui::ui::input_pane_line_count().expect("input snapshot");
    assert!(
        wrapped_rows >= 2,
        "expected the input to soft-wrap, got {wrapped_rows} rows"
    );

    let points = input_pane_screen_points(30, 20);
    let start = points
        .iter()
        .find(|(_, _, p)| p.abs_line == 0 && p.column == 0)
        .map(|(c, r, _)| (*c, *r))
        .expect("screen cell for wrap start");
    let last_line = wrapped_rows - 1;
    let end = points
        .iter()
        .filter(|(_, _, p)| p.abs_line == last_line)
        .max_by_key(|(_, _, p)| p.column)
        .map(|(c, r, _)| (*c, *r))
        .expect("screen cell for wrap end");

    let copied = drag_copy(&mut app, start, end);
    // A soft wrap is a rendering artifact: the copied text must be the
    // original logical line with no injected newline.
    assert_eq!(copied, text);
    assert!(!copied.contains('\n'));
}

#[test]
fn test_chat_drag_into_composer_clamps_to_chat_pane() {
    let _render_lock = scroll_render_test_lock();
    let mut app = create_test_app();
    app.display_messages = vec![DisplayMessage {
        role: "user".to_string(),
        content: "transcript prompt line".to_string(),
        tool_calls: vec![],
        duration_secs: None,
        title: None,
        tool_data: None,
    }];
    app.bump_display_messages_version();
    app.input = "draft under composition".to_string();
    app.cursor_pos = app.input.len();

    let backend = ratatui::backend::TestBackend::new(80, 24);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create test terminal");
    render_and_snap(&app, &mut terminal);

    // Anchor on a chat transcript cell.
    let (chat_col, chat_row, chat_point) = (0..24u16)
        .flat_map(|row| (0..80u16).map(move |col| (col, row)))
        .find_map(|(col, row)| {
            crate::tui::ui::copy_point_from_screen(col, row)
                .filter(|p| p.pane == crate::tui::CopySelectionPane::Chat)
                .map(|p| (col, row, p))
        })
        .expect("a chat cell to anchor on");
    // A second chat cell that resolves to a *different* logical point: the
    // same-cell drag-jitter guard keeps the press armed (dragging never
    // starts) while press and motion map to the identical point, so the
    // in-pane motion must genuinely move the selection cursor.
    let (chat_col2, chat_row2, _) = (0..24u16)
        .flat_map(|row| (0..80u16).map(move |col| (col, row)))
        .find_map(|(col, row)| {
            crate::tui::ui::copy_point_from_screen(col, row)
                .filter(|p| p.pane == crate::tui::CopySelectionPane::Chat && *p != chat_point)
                .map(|p| (col, row, p))
        })
        .expect("a second distinct chat cell");

    // Composer row to drag into.
    let input_points = input_pane_screen_points(80, 24);
    let (input_col, input_row) = input_points
        .iter()
        .map(|(c, r, _)| (*c, *r))
        .next()
        .expect("composer cell");

    let copied = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let copied_for_closure = copied.clone();
    app.handle_copy_selection_mouse_with(
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: chat_col,
            row: chat_row,
            modifiers: KeyModifiers::empty(),
        },
        |_| true,
    );
    // Move within the chat pane first (real drags pass through cells), then
    // into the composer.
    app.handle_copy_selection_mouse_with(
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: chat_col2,
            row: chat_row2,
            modifiers: KeyModifiers::empty(),
        },
        |_| true,
    );
    app.handle_copy_selection_mouse_with(
        MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: input_col,
            row: input_row,
            modifiers: KeyModifiers::empty(),
        },
        |_| true,
    );
    // The selection must stay clamped to the chat pane.
    assert_eq!(
        app.current_copy_selection_pane(),
        Some(crate::tui::CopySelectionPane::Chat)
    );
    app.handle_copy_selection_mouse_with(
        MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: input_col,
            row: input_row,
            modifiers: KeyModifiers::empty(),
        },
        |text| {
            *copied_for_closure.lock().unwrap() = text.to_string();
            true
        },
    );

    let copied = copied.lock().unwrap().clone();
    assert!(
        !copied.contains("draft under composition"),
        "cross-pane drag must not leak composer text into a chat selection, got {copied:?}"
    );
}

#[test]
fn test_input_composer_click_still_moves_caret() {
    let _render_lock = scroll_render_test_lock();
    let mut app = create_test_app();
    app.input = "caret target".to_string();
    app.cursor_pos = 0;

    let backend = ratatui::backend::TestBackend::new(80, 24);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create test terminal");
    render_and_snap(&app, &mut terminal);

    // Click (press + release, no drag) in the middle of the typed text.
    let points = input_pane_screen_points(80, 24);
    let (col, row, point) = points
        .iter()
        .find(|(_, _, p)| p.abs_line == 0 && p.column == 6)
        .copied()
        .expect("screen cell inside the typed text");

    app.handle_mouse_event(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: col,
        row,
        modifiers: KeyModifiers::empty(),
    });
    app.handle_mouse_event(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column: col,
        row,
        modifiers: KeyModifiers::empty(),
    });

    assert_eq!(
        app.cursor_pos, point.column,
        "plain click in the composer must reposition the caret"
    );
    // No selection was made or copied by the plain click.
    assert!(app.copy_selection_anchor.is_none());
    assert_ne!(app.status_notice(), Some("Copied selection".to_string()));
}

#[test]
fn test_input_composer_click_after_lost_release_uses_the_drawn_rows() {
    with_temp_jcode_home(|| {
        let _render_lock = scroll_render_test_lock();
        let mut app = create_test_app();
        app.input = (0..60)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        app.cursor_pos = app.input.len();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        render_and_snap(&app, &mut terminal);
        let points = input_pane_screen_points(80, 24);
        let event = |kind, col, row| MouseEvent {
            kind,
            column: col,
            row,
            modifiers: KeyModifiers::empty(),
        };
        let (first, last) = (points.first().unwrap(), points.last().unwrap());
        app.handle_copy_selection_mouse_with(
            event(MouseEventKind::Down(MouseButton::Left), last.0, last.1),
            |_| true,
        );
        app.handle_copy_selection_mouse_with(
            event(MouseEventKind::Drag(MouseButton::Left), first.0, first.1),
            |_| true,
        );
        render_and_snap(&app, &mut terminal);
        for _ in 0..3 {
            assert!(app.progress_copy_selection_edge_autoscroll());
            render_and_snap(&app, &mut terminal);
        }

        // The button was released outside the terminal, so no Up event arrived.
        let (col, row, point) = input_pane_screen_points(80, 24)[0];
        app.handle_mouse_event(event(MouseEventKind::Down(MouseButton::Left), col, row));
        let expected = app
            .input
            .split_inclusive('\n')
            .take(point.abs_line)
            .map(str::len)
            .sum::<usize>()
            + point.column;
        assert_eq!(app.cursor_pos, expected);
    });
}

#[test]
fn test_input_composer_click_beside_centered_dictation_hits_the_drawn_column() {
    with_temp_jcode_home(|| {
        let _render_lock = scroll_render_test_lock();
        let mut app = create_test_app();
        app.set_centered(true);
        app.input = "fix the parser".to_string();
        app.cursor_pos = 0;
        // A time in the future keeps the preview from going stale on a slow machine.
        app.external_voice = Some((
            crate::protocol::VoiceActivity::Recording {
                elapsed_ms: 100,
                levels: vec![0.2],
                live: "and then run the tests".to_string(),
            },
            Instant::now() + Duration::from_secs(3600),
        ));
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        let screen = render_and_snap(&app, &mut terminal);
        let (row, line) = screen
            .lines()
            .enumerate()
            .find(|(_, line)| line.contains("fix the parser and then run the tests"))
            .unwrap_or_else(|| panic!("dictation must be drawn after the input:\n{screen}"));
        let col = line[..line.find("parser").unwrap()].chars().count();
        app.handle_mouse_event(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col as u16,
            row: row as u16,
            modifiers: KeyModifiers::empty(),
        });
        assert_eq!(app.cursor_pos, "fix the ".len(), "{screen}");
    });
}

#[test]
fn test_input_composer_drag_then_release_copies_via_full_mouse_path() {
    let _render_lock = scroll_render_test_lock();
    let mut app = create_test_app();
    app.input = "full path check".to_string();
    app.cursor_pos = app.input.len();

    let backend = ratatui::backend::TestBackend::new(80, 24);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create test terminal");
    render_and_snap(&app, &mut terminal);

    let points = input_pane_screen_points(80, 24);
    let start = points
        .iter()
        .find(|(_, _, p)| p.abs_line == 0 && p.column == 0)
        .map(|(c, r, _)| (*c, *r))
        .expect("start cell");
    let end = points
        .iter()
        .filter(|(_, _, p)| p.abs_line == 0)
        .max_by_key(|(_, _, p)| p.column)
        .map(|(c, r, _)| (*c, *r))
        .expect("end cell");

    // Full handle_mouse_event path: press, drag, release. The release attempts
    // a real clipboard copy, which may fail in CI, but the selection path must
    // have run and reported one of the copy outcomes.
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

    assert!(
        matches!(
            app.status_notice().as_deref(),
            Some("Copied selection · highlight remains visible") | Some("Failed to copy selection")
        ),
        "drag release over the composer must attempt a copy, got {:?}",
        app.status_notice()
    );
}
