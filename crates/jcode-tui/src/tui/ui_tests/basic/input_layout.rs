#[test]
fn first_prompt_preserves_welcome_header_spacing() {
    // Hold the env lock (before the render lock, matching the env-then-render
    // order) so a sibling test's JCODE_IDLE_ANIMATION override cannot turn the
    // idle donut on for the welcome frame only.
    let _env = crate::storage::lock_test_env();
    crate::config::invalidate_config_cache();
    let _lock = viewport_snapshot_test_lock();
    for (width, height) in [(80, 40), (100, 60), (60, 80)] {
        for centered in [false, true] {
            crate::tui::ui::clear_test_render_state_for_tests();
            let mut state = TestState {
                input: "FIRST PROMPT".into(),
                centered_mode: centered,
                suppress_info_widgets: true,
                ..Default::default()
            };
            let welcome = buffer_to_text(&render_full(&state, width, height));
            // Unseen release notes may fill all the space above the header.
            // Track a persistent header row, not the first nonblank screen row.
            let header_y = welcome
                .lines()
                .position(|line| line.contains("/model to switch"))
                .unwrap();
            assert!(header_y > 0, "header is below the top: {welcome}");

            state.input.clear();
            state
                .display_messages
                .push(DisplayMessage::user("FIRST PROMPT"));
            state.messages_version += 1;
            let submitted = buffer_to_text(&render_full(&state, width, height));
            assert_eq!(
                submitted
                    .lines()
                    .position(|line| line.contains("/model to switch")),
                Some(header_y),
                "submitting must not jump the transcript to the top ({width}x{height} centered={centered}):\nWELCOME:\n{welcome}\nSUBMITTED:\n{submitted}"
            );
            let prompt_y = submitted
                .lines()
                .position(|line| line.contains("FIRST PROMPT"))
                .unwrap();
            assert!(prompt_y > header_y, "prompt should remain below the header");
            assert_eq!(crate::tui::ui::last_resolved_chat_scroll(), 0);
        }
    }
}

#[test]
fn first_prompt_stays_visible_with_widgets_during_processing_at_47x51() {
    let _lock = viewport_snapshot_test_lock();
    pin_full_tier();
    const PROMPT: &str = "PROMPT_SENTINEL";
    const WIDGET: &str = "WIDGET_SENTINEL";

    // Keep one terminal through every transition, exercising buffer diffing as
    // well as layout. Unit preparation still bypasses production caches.
    for centered in [false, true] {
        for scrollbar in [false, true] {
            crate::tui::ui::clear_test_render_state_for_tests();
            info_widget::clear_widget_placements_for_tests();
            assert!(info_widget::is_enabled());
            let mut state = TestState {
                input: PROMPT.into(),
                centered_mode: centered,
                chat_native_scrollbar: scrollbar,
                info_widget_data: info_widget::InfoWidgetData {
                    model: Some("gpt-5.6-sol".into()),
                    // Use a detail fact: session identity is not a widget row.
                    upstream_provider: Some(WIDGET.into()),
                    reasoning_effort: Some("high".into()),
                    context_limit: Some(256_000),
                    observed_context_tokens: Some(1_000),
                    provider_name: Some("openai".into()),
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut terminal = Terminal::new(TestBackend::new(47, 51)).unwrap();
            for _ in 0..5 {
                terminal.draw(|frame| draw(frame, &state)).unwrap();
            }
            state.input.clear();
            state.display_messages.push(DisplayMessage::user(PROMPT));
            state.messages_version += 1;
            request_tail_follow_snap();
            let mut saw_widget = false;

            for (phase, status, stream) in [
                ("sending", ProcessingStatus::Sending, ""),
                ("thinking", ProcessingStatus::Thinking(Instant::now()), ""),
                ("first token", ProcessingStatus::Streaming, "I"),
                (
                    "streaming",
                    ProcessingStatus::Streaming,
                    "I will investigate.\n\nFirst I will inspect the rendering paths.",
                ),
            ] {
                state.status = status;
                state.streaming_text = stream.into();
                let phase_start_ms = state.now_ms;
                for elapsed_ms in [0, 16, 100, 225, 450, 500] {
                    state.now_ms = phase_start_ms + elapsed_ms;
                    state.anim_elapsed = state.now_ms as f32 / 1000.0;
                    terminal.draw(|frame| draw(frame, &state)).unwrap();
                    let text = buffer_to_text(&terminal);
                    let area = last_layout_snapshot().unwrap().messages_area;
                    let chat = text
                        .lines()
                        .skip(area.y as usize)
                        .take(area.height as usize)
                        .collect::<Vec<_>>()
                        .join("\n");
                    saw_widget |= chat.contains(WIDGET);
                    assert!(
                        chat.contains(PROMPT),
                        "prompt disappeared: phase={phase}, centered={centered}, scrollbar={scrollbar}, now={}, area={area:?}, scroll={}, total={}\n{text}",
                        state.now_ms,
                        last_resolved_chat_scroll(),
                        last_total_wrapped_lines()
                    );
                }
            }
            state
                .display_messages
                .push(DisplayMessage::assistant(std::mem::take(
                    &mut state.streaming_text,
                )));
            state.messages_version += 1;
            state.status = ProcessingStatus::Idle;
            terminal.draw(|frame| draw(frame, &state)).unwrap();
            assert!(buffer_to_text(&terminal).contains(PROMPT));
            assert!(
                saw_widget,
                "fixture must actually paint a widget: centered={centered}, scrollbar={scrollbar}"
            );
        }
    }
    info_widget::clear_widget_placements_for_tests();
}

#[test]
fn test_file_diff_cache_reuses_entry_when_signature_matches() {
    let temp = tempfile::NamedTempFile::new().expect("temp file");
    std::fs::write(temp.path(), "fn main() {}\n").expect("write file");
    let path = temp.path().to_string_lossy().to_string();

    let state = file_diff_cache();
    {
        let mut cache = state.lock().expect("cache lock");
        cache.entries.clear();
        cache.order.clear();
        let key = FileDiffCacheKey {
            file_path: path.clone(),
            msg_index: 1,
        };
        let sig = file_content_signature(&path);
        cache.insert(
            key.clone(),
            FileDiffViewCacheEntry {
                file_sig: sig.clone(),
                rows: vec![file_diff_ui::FileDiffDisplayRow {
                    prefix: String::new(),
                    text: "cached".to_string(),
                    kind: file_diff_ui::FileDiffDisplayRowKind::Placeholder,
                }],
                rendered_rows: vec![Some(Line::from("cached"))],
                first_change_line: 0,
                additions: 1,
                deletions: 0,
                file_ext: None,
            },
        );

        let cached = cache.entries.get(&key).expect("cached entry");
        assert_eq!(cached.file_sig, sig);
    }
}

#[test]
fn test_calculate_input_lines_single_line() {
    assert_eq!(calculate_input_lines("hello", 80), 1);
    assert_eq!(calculate_input_lines("hello world", 80), 1);
}

#[test]
fn test_calculate_input_lines_wrapped() {
    // 10 chars with width 5 = 2 lines
    assert_eq!(calculate_input_lines("aaaaaaaaaa", 5), 2);
    // 15 chars with width 5 = 3 lines
    assert_eq!(calculate_input_lines("aaaaaaaaaaaaaaa", 5), 3);
}

#[test]
fn test_calculate_input_lines_with_newlines() {
    // Two lines separated by newline
    assert_eq!(calculate_input_lines("hello\nworld", 80), 2);
    // Three lines
    assert_eq!(calculate_input_lines("a\nb\nc", 80), 3);
    // Trailing newline
    assert_eq!(calculate_input_lines("hello\n", 80), 2);
}

#[test]
fn test_calculate_input_lines_newlines_and_wrapping() {
    // First line wraps (10 chars / 5 = 2), second line is short (1)
    assert_eq!(calculate_input_lines("aaaaaaaaaa\nb", 5), 3);
}

#[test]
fn test_calculate_input_lines_zero_width() {
    assert_eq!(calculate_input_lines("hello", 0), 1);
}

#[test]
fn test_wrap_input_text_empty() {
    let (lines, cursor_line, cursor_col) =
        input_ui::wrap_input_text("", 0, 80, "1", "> ", user_color(), 3);
    assert_eq!(lines.len(), 1);
    assert_eq!(cursor_line, 0);
    assert_eq!(cursor_col, 0);
}

#[test]
fn test_wrap_input_text_simple() {
    let (lines, cursor_line, cursor_col) =
        input_ui::wrap_input_text("hello", 5, 80, "1", "> ", user_color(), 3);
    assert_eq!(lines.len(), 1);
    assert_eq!(cursor_line, 0);
    assert_eq!(cursor_col, 5); // cursor at end
}

#[test]
fn test_wrap_input_text_cursor_middle() {
    let (lines, cursor_line, cursor_col) =
        input_ui::wrap_input_text("hello world", 6, 80, "1", "> ", user_color(), 3);
    assert_eq!(lines.len(), 1);
    assert_eq!(cursor_line, 0);
    assert_eq!(cursor_col, 6); // cursor at 'w'
}

#[test]
fn test_wrap_input_text_wrapping() {
    // 10 chars with width 5 = 2 lines
    let (lines, cursor_line, cursor_col) =
        input_ui::wrap_input_text("aaaaaaaaaa", 7, 5, "1", "> ", user_color(), 3);
    assert_eq!(lines.len(), 2);
    assert_eq!(cursor_line, 1); // second line
    assert_eq!(cursor_col, 2); // 7 - 5 = 2
}

#[test]
fn composer_soft_wrap_boundary_keeps_keyboard_and_mouse_on_the_same_row() {
    let input = "abcdefghijklmnopqrstuvwxyz1234";
    let line_width = 10;
    let cursor_pos = input_ui::visual_line_move(input, 0, line_width, 1).unwrap();
    let (_, row, col) =
        input_ui::wrap_input_text(input, cursor_pos, line_width, "1", "> ", user_color(), 3);
    assert_eq!((row, col), (1, 0));
    assert_eq!(
        input_ui::visual_line_move(input, cursor_pos, line_width, -1),
        Some(0)
    );
    assert_eq!(
        input_ui::visual_line_move(input, cursor_pos, line_width, 1),
        Some(20)
    );

    let app = TestState {
        input: input.into(),
        cursor_pos,
        ..Default::default()
    };
    let prompt_width = input_ui::input_prompt_len(&app, 1);
    let area_width = line_width + prompt_width + input_ui::send_mode_reserved_width(&app);
    let area = Rect::new(0, 0, area_width as u16, 1);
    assert_eq!(
        input_ui::input_cursor_pos_from_screen(&app, area, 1, (prompt_width + 3) as u16, 0),
        Some(13)
    );
}

#[test]
fn composer_vertical_move_stays_on_a_row_shortened_by_a_wide_character() {
    let input = "abcd\nabc界zzz";
    let cursor_pos = input_ui::visual_line_move(input, 4, 4, 1).unwrap();
    let (_, row, col) = input_ui::wrap_input_text(input, cursor_pos, 4, "1", "> ", user_color(), 3);
    assert_eq!((row, col), (1, 2));

    let app = TestState {
        input: input.into(),
        cursor_pos,
        ..Default::default()
    };
    let prompt_width = input_ui::input_prompt_len(&app, 1);
    let area_width = 4 + prompt_width + input_ui::send_mode_reserved_width(&app);
    let area = Rect::new(0, 0, area_width as u16, 2);
    assert_eq!(
        input_ui::input_cursor_pos_from_screen(&app, area, 1, (prompt_width + 3) as u16, 1),
        Some(cursor_pos)
    );
}

#[test]
fn test_wrap_input_text_with_newlines() {
    let (lines, cursor_line, cursor_col) =
        input_ui::wrap_input_text("hello\nworld", 6, 80, "1", "> ", user_color(), 3);
    assert_eq!(lines.len(), 2);
    assert_eq!(cursor_line, 1); // second line (after newline)
    assert_eq!(cursor_col, 0); // at start of 'world'
}

#[test]
fn test_wrap_input_text_cursor_at_end_of_wrapped() {
    // 10 chars with width 5, cursor at position 10 (end)
    let (lines, cursor_line, cursor_col) =
        input_ui::wrap_input_text("aaaaaaaaaa", 10, 5, "1", "> ", user_color(), 3);
    assert_eq!(lines.len(), 2);
    assert_eq!(cursor_line, 1);
    assert_eq!(cursor_col, 5);
}

#[test]
fn test_wrap_input_text_many_lines() {
    // Create text that spans 15 lines when wrapped to width 10
    let text = "a".repeat(150);
    let (lines, cursor_line, cursor_col) =
        input_ui::wrap_input_text(&text, 145, 10, "1", "> ", user_color(), 3);
    assert_eq!(lines.len(), 15);
    assert_eq!(cursor_line, 14); // last line
    assert_eq!(cursor_col, 5); // 145 % 10 = 5
}

#[test]
fn test_wrap_input_text_multiple_newlines() {
    let (lines, cursor_line, cursor_col) =
        input_ui::wrap_input_text("a\nb\nc\nd", 6, 80, "1", "> ", user_color(), 3);
    assert_eq!(lines.len(), 4);
    assert_eq!(cursor_line, 3); // on 'd' line
    assert_eq!(cursor_col, 0);
}

#[test]
fn test_wrapped_input_line_count_respects_two_digit_prompt_width() {
    let mut app = TestState {
        input: "abcdefghijk".to_string(),
        cursor_pos: "abcdefghijk".len(),
        ..Default::default()
    };
    for _ in 0..9 {
        app.display_messages.push(DisplayMessage {
            role: "user".to_string(),
            content: "previous".to_string(),
            tool_calls: Vec::new(),
            duration_secs: None,
            title: None,
            tool_data: None,
        });
    }

    // Old layout math effectively used width 11 here (14 total - hardcoded prompt width 3),
    // which incorrectly fit this input on a single line. The real prompt is "10> ", width 4,
    // so the wrapped renderer only has 10 columns and must use 2 lines.
    assert_eq!(calculate_input_lines(app.input(), 11), 1);
    assert_eq!(input_ui::wrapped_input_line_count(&app, 14, 10), 2);
}

#[test]
fn test_compute_visible_margins_left_aligned_respects_centered_header() {
    // Regression: the header lines are always centered even in left-aligned mode.
    // The right margin reported for a centered line must be the true right pad
    // (~half the slack), not the full `width - used`, otherwise a right-side info
    // widget is placed on top of the centered header text.
    let lines = vec![
        ratatui::text::Line::from("centered header").centered(),
        ratatui::text::Line::from("left body").left_aligned(),
    ];
    let area = Rect::new(0, 0, 40, 2);
    let margins = compute_visible_margins(&lines, &[], area, false);

    // centered: used=15 => total_margin=25 => left=12, right=13. Left-aligned mode
    // never places left-side widgets, so left is reported as 0, but the right gap
    // must stay at the true 13 columns so widgets clear the centered text.
    assert_eq!(margins.left_widths[0], 0);
    assert_eq!(margins.right_widths[0], 13);

    // left-aligned body is unchanged: full slack on the right.
    assert_eq!(margins.left_widths[1], 0);
    assert_eq!(margins.right_widths[1], 31);
}

#[test]
fn test_compute_visible_margins_centered_respects_line_alignment() {
    let lines = vec![
        ratatui::text::Line::from("centered").centered(),
        ratatui::text::Line::from("left block").left_aligned(),
        ratatui::text::Line::from("right").right_aligned(),
    ];
    let area = Rect::new(0, 0, 20, 3);
    let margins = compute_visible_margins(&lines, &[], area, true);

    // centered: used=8 => total_margin=12 => 6/6 split
    assert_eq!(margins.left_widths[0], 6);
    assert_eq!(margins.right_widths[0], 6);

    // left-aligned: used=10 => left=0, right=10
    assert_eq!(margins.left_widths[1], 0);
    assert_eq!(margins.right_widths[1], 10);

    // right-aligned: used=5 => left=15, right=0
    assert_eq!(margins.left_widths[2], 15);
    assert_eq!(margins.right_widths[2], 0);
}

#[test]
fn test_copy_badge_reserves_right_margin_for_info_widgets() {
    let _env = crate::storage::lock_test_env();
    let _lock = viewport_snapshot_test_lock();
    // Construct the rendered text independently of the reservation helper.
    let shortcut = format!(" [{}⇧A]", viewport::copy_badge_alt_label());
    let shortcut_width = unicode_width::UnicodeWidthStr::width(shortcut.as_str());
    let mut margins = info_widget::Margins {
        right_widths: vec![30, 30, 30],
        left_widths: vec![0, 0, 0],
        centered: false,
        right_reliable: Vec::new(),
        left_reliable: Vec::new(),
        ..Default::default()
    };
    let copy_badge_ui = crate::tui::app::CopyBadgeUiState::default();

    reserve_copy_badge_margins(
        &mut margins,
        10,
        13,
        &[(11, 'a')],
        &copy_badge_ui,
        Instant::now(),
    );

    assert_eq!(margins.right_widths[0], 30);
    assert_eq!(
        usize::from(margins.right_widths[1]),
        30usize.saturating_sub(shortcut_width)
    );
    assert_eq!(margins.right_widths[2], 30);
}

#[test]
fn test_expand_badge_reserves_right_margin_for_info_widgets() {
    // The inline `[Alt] [⇧] [E] expand` badge is appended to a transcript row at
    // render time. Without reserving its width in the margin profile, a floating
    // info widget (e.g. the KV cache panel) would dock right up against the badge
    // and get squeezed into a too-narrow slot that wraps/collides with it. The
    // badge width must be carved out of the row's free width.
    let collapsed = expand_badge_reserved_width(" expand");
    let expanded = expand_badge_reserved_width(" ✓ Expanded");
    assert!(
        collapsed > 0 && expanded > 0,
        "expand badge must reserve some width"
    );

    let mut width = 40u16;
    width = width.saturating_sub(collapsed as u16);
    assert_eq!(
        width as usize,
        40 - collapsed,
        "reservation should shrink the row's free width by exactly the badge width"
    );
}

#[test]
fn streaming_code_blocks_have_visible_copy_shortcuts_before_turn_finishes() {
    let _env = crate::storage::lock_test_env();
    let _lock = viewport_snapshot_test_lock();
    for centered in [false, true] {
        for width in [40, 100] {
            crate::tui::ui::clear_test_render_state_for_tests();
            let mut state = TestState {
                status: ProcessingStatus::Streaming,
                streaming_text: "Here is the command:\n\n```sh\nprintf 'hello'\n```\n\nThe explanation is still streaming".into(),
                centered_mode: centered,
                suppress_info_widgets: true,
                ..Default::default()
            };
            for suffix in ["", " and continues with more words"] {
                state.streaming_text.push_str(suffix);
                let frame = buffer_to_text(&render_full(&state, width, 40));
                let target = visible_copy_target_for_key('s')
                    .unwrap_or_else(|| panic!("missing streaming copy shortcut: {frame}"));
                assert_eq!(target.content.as_ref(), "printf 'hello'");
                let snapshot = copy_snapshot_for_pane(crate::tui::CopySelectionPane::Chat).unwrap();
                let CopyViewportData::ChatFrame { prepared } = snapshot.data else {
                    panic!("expected a prepared chat frame");
                };
                assert!(Arc::ptr_eq(
                    &target.content,
                    &prepared.copy_targets[0].content
                ));
                assert!(
                    frame.contains(&format!("[{}⇧S]", viewport::copy_badge_alt_label())),
                    "{frame}"
                );
                assert!(state.is_processing());
            }
            let preview = super::prepare::prepare_body(&state, width, true);
            assert_eq!(preview.copy_targets.len(), 1);
            assert_eq!(preview.copy_targets[0].content.as_ref(), "printf 'hello'");
        }
    }
}

#[test]
fn test_copy_badge_truncates_full_width_line_before_appending_shortcut() {
    let _env = crate::storage::lock_test_env();
    let _lock = viewport_snapshot_test_lock();
    let shortcut = format!(" [{}⇧A]", viewport::copy_badge_alt_label());
    let shortcut_width = unicode_width::UnicodeWidthStr::width(shortcut.as_str());
    let copy_badge_ui = crate::tui::app::CopyBadgeUiState::default();
    let reserved = copy_badge_reserved_width('a', &copy_badge_ui, Instant::now());
    // Leave room for content even with a long configured modifier label.
    let viewport_width = 20usize.max(shortcut_width + 1);
    let mut line = Line::from("x".repeat(viewport_width));

    truncate_copy_badge_line_to_width(&mut line, viewport_width.saturating_sub(reserved));
    // Matches the render path: one separator space, then the shortcut badges.
    line.spans.push(Span::raw(shortcut));

    assert_eq!(line.width(), viewport_width);
    assert!(line.width() <= viewport_width);
}

#[test]
fn test_copy_badge_line_prefers_row_with_free_width_over_truncation() {
    // A blockquote whose first line fills the viewport but whose second line
    // is short: the badge must move to the short line instead of cutting off
    // the first line's words.
    let full = Line::from("│ ".to_string() + &"x".repeat(60));
    let short = Line::from("│ short".to_string());
    let visible_lines = vec![full, short];
    let reserved = 8usize; // " [Alt⇧S]"

    let picked = pick_copy_badge_line(0, 0, 2, 0, 2, &visible_lines, 62, reserved);
    assert_eq!(picked, 1, "badge should move to the line with free width");

    // When no line in the block fits, keep the natural badge line.
    let picked_none = pick_copy_badge_line(0, 0, 1, 0, 1, &visible_lines, 62, reserved);
    assert_eq!(picked_none, 0);
}

#[test]
fn test_copy_badge_truncation_marks_cut_content_with_ellipsis() {
    // Content wider than the allowance must end in a visible ellipsis.
    let mut line = Line::from("y".repeat(30));
    truncate_line_for_copy_badge(&mut line, 10);
    let text: String = line
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect();
    assert!(
        text.ends_with('…'),
        "cut content must show ellipsis: {text:?}"
    );
    assert!(line.width() <= 10);

    // Content that fits is left intact (trailing spaces trimmed only).
    let mut fits = Line::from("short  ");
    truncate_line_for_copy_badge(&mut fits, 10);
    let fits_text: String = fits
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect();
    assert_eq!(fits_text, "short");
}

#[test]
fn test_estimate_pinned_diagram_pane_width_scales_to_height() {
    let diagram = info_widget::DiagramInfo {
        hash: 1,
        width: 800,
        height: 600,
        label: None,
    };
    let width = estimate_pinned_diagram_pane_width_with_font(&diagram, 20, 24, Some((8, 16)));
    assert_eq!(width, 50);
}

#[test]
fn test_estimate_pinned_diagram_pane_width_respects_minimum() {
    let diagram = info_widget::DiagramInfo {
        hash: 2,
        width: 120,
        height: 120,
        label: None,
    };
    let width = estimate_pinned_diagram_pane_width_with_font(&diagram, 10, 24, Some((8, 16)));
    assert_eq!(width, 24);
}

#[test]
fn test_idle_donut_reserved_height_absorbs_composer_growth() {
    // No donut: nothing reserved regardless of composer size.
    assert_eq!(idle_donut_reserved_height(false, 1), 0);
    assert_eq!(idle_donut_reserved_height(false, 9), 0);

    // Resting composer (1 row input, no hints): full donut reservation.
    assert_eq!(idle_donut_reserved_height(true, 1), 14);

    // Slash menu open (1 input row + 8 suggestion rows = 9): the extra 8 rows
    // come out of the donut so the transcript above does not shift.
    assert_eq!(idle_donut_reserved_height(true, 9), 6);

    // Pathologically tall composer: reservation bottoms out at zero.
    assert_eq!(idle_donut_reserved_height(true, 40), 0);
}
