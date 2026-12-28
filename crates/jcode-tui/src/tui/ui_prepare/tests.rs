use super::*;

#[test]
fn grapheme_selection_tabs_are_source_not_display_cells() {
    use ui::display_width::display_col_slice_copy;
    use ui::selection_highlight::highlight_line_selection;

    let text = "alpha\tBCdefg";
    let row = Line::raw(text);
    let painted = highlight_line_selection(&row, 6, 9);
    let highlighted: String = painted
        .spans
        .iter()
        .filter(|s| s.style.bg.is_some())
        .map(|s| s.content.as_ref())
        .collect();
    assert_eq!(highlighted, "Cde");
    assert_eq!(display_col_slice_copy(text, 6, 9), "Cde");
    assert_eq!(display_col_slice_copy(text, 0, 11), text);

    // A tab before the soft break must not move the next row's source offset.
    for prepared in [
        wrap_lines(vec![row.clone()], &[], &[], &[], 7),
        wrap_lines_with_map(vec![row], Vec::new(), &[], &[], &[], &[], 7, &[], &[], &[]),
    ] {
        assert_eq!(prepared.wrapped_lines.len(), 2);
        let map = prepared.wrapped_line_map[1];
        assert_eq!((map.start_col, map.end_col), (5, 11));
        assert_eq!(
            display_col_slice_copy(text, map.start_col + 1, map.start_col + 4),
            "Cde"
        );
    }
}

#[test]
fn grapheme_selection_matches_highlight_and_raw_columns_after_wrapping() {
    use ui::display_width::display_col_slice_copy;
    use ui::selection_highlight::highlight_line_selection;

    let text = "aa👩‍💻bcdefghijk";
    for width in [5, 6, 8, 20] {
        let prepared = wrap_lines_with_map(
            vec![Line::raw(text)],
            Vec::new(),
            &[],
            &[],
            &[],
            &[],
            width,
            &[],
            &[],
            &[],
        );
        for (row, map) in prepared
            .wrapped_lines
            .iter()
            .zip(prepared.wrapped_line_map.iter())
        {
            let shown = ui::line_plain_text(row);
            assert_eq!(
                display_col_slice_copy(text, map.start_col, map.end_col),
                shown
            );
            for col in 0..row.width() {
                let painted = highlight_line_selection(row, col, col + 1);
                let highlighted: String = painted
                    .spans
                    .iter()
                    .filter(|s| s.style.bg.is_some())
                    .map(|s| s.content.as_ref())
                    .collect();
                let start = map.start_col + col;
                assert_eq!(
                    display_col_slice_copy(text, start, start + 1),
                    highlighted,
                    "width={width} row={shown:?} col={col}"
                );
            }
        }
    }
}

#[test]
fn body_wrap_moves_selection_text_without_flattening_or_copying_it() {
    let text = "wide 界 selection with combining e\u{301} "
        .repeat(512)
        .into_boxed_str()
        .into_string();
    let ptr = text.as_ptr();
    let map = WrappedLineMap {
        raw_line: 0,
        start_col: 0,
        end_col: 4,
    };
    let prepared = wrap_lines_with_map(
        vec![Line::raw("wide")],
        vec![text],
        &[Some(map)],
        &[],
        &[],
        &[],
        80,
        &[],
        &[],
        &[],
    );
    assert_eq!(prepared.raw_plain_lines[0].as_ptr(), ptr);
    assert!(prepared.raw_plain_lines[0].contains("界 selection"));
    assert_eq!(prepared.wrapped_line_map[0].end_col, 4);
}

#[test]
fn header_invalidation_discards_composed_account_quota_frames() {
    let prepared = Arc::new(PreparedChatFrame::from_single(Arc::new(
        empty_prepared_messages(),
    )));
    let key = FullPrepCacheKey {
        width: 120,
        height: 40,
        diff_mode: crate::config::DiffDisplayMode::Off,
        messages_version: 0,
        diagram_mode: crate::config::DiagramDisplayMode::Pinned,
        centered: false,
        compact_thinking: false,
        mermaid_aspect_bucket: None,
        is_processing: false,
        streaming_text_len: 0,
        streaming_text_hash: 0,
        batch_progress_hash: 0,
        inline_images_signature: (0, 0),
        inline_images_visible: true,
        expanded_images_version: 0,
        swarm_members_signature: 0,
        latex_rendering: crate::config::LatexRenderingMode::default(),
        show_link_urls: false,
        last_response_age_label: None,
    };
    {
        let mut cache = full_prep_cache().lock().unwrap();
        cache.insert(key.clone(), prepared);
        assert!(cache.get_exact(&key).is_some());
    }
    *header_prep_cache().lock().unwrap() = Some(HeaderPrepCacheState {
        signature: 42,
        built_at: Instant::now(),
        prepared: (Arc::new(empty_prepared_messages()), 0),
    });
    invalidate_header_prep_cache();
    assert!(header_prep_cache().lock().unwrap().is_none());
    let mut cache = full_prep_cache().lock().unwrap();
    assert!(cache.get_exact(&key).is_none());
    assert!(cache.oversized_entries.is_empty());
}

#[test]
fn centered_mode_centers_unstructured_messages_and_preserves_structured_left_blocks() {
    for role in ["user", "assistant", "meta", "usage", "error", "memory"] {
        assert_eq!(
            default_message_alignment(role, true),
            ratatui::layout::Alignment::Center,
            "role {role} should default to centered alignment"
        );
    }
    for role in ["tool", "system", "swarm", "background_task"] {
        assert_eq!(
            default_message_alignment(role, true),
            ratatui::layout::Alignment::Left,
            "role {role} should keep left/default alignment"
        );
    }
}

#[test]
fn prepare_body_preserves_multiline_user_prompt_lines() {
    let mut lines = Vec::new();
    let mut raw_plain_lines = Vec::new();
    let mut line_raw_overrides = Vec::new();
    let mut line_copy_offsets = Vec::new();
    let mut user_line_indices = Vec::new();

    push_user_prompt_lines(
        &mut lines,
        &mut raw_plain_lines,
        &mut line_raw_overrides,
        &mut line_copy_offsets,
        &mut user_line_indices,
        1,
        user_color(),
        "first line\nsecond line\n\nthird line",
        ratatui::layout::Alignment::Left,
    );

    let plain: Vec<String> = lines.iter().map(ui::line_plain_text).collect();

    assert_eq!(plain.len(), 4);
    assert_eq!(plain[0], "1› first line");
    assert_eq!(plain[1], "   second line");
    assert_eq!(plain[2], "   ");
    assert_eq!(plain[3], "   third line");
    assert_eq!(
        raw_plain_lines,
        vec!["first line", "second line", "", "third line"]
    );
    assert_eq!(user_line_indices, vec![0]);
    assert_eq!(line_copy_offsets, vec![3, 3, 3, 3]);
}

/// A wrapped row re-seeds its prefix: list items repeat their hanging indent
/// (`• ` / `1. ` as spaces), blockquotes repeat their `│ ` gutter. Those columns
/// are display-only, so the rows must still tile the raw line exactly and each
/// continuation row must skip the prefix. Regression test for drag-to-copy
/// returning shifted text on wrapped rows.
#[test]
fn wrapped_row_map_tiles_raw_line_and_skips_repeated_prefix() {
    let cases = [
        "- item one that is long enough to wrap several times over so we can see the hanging indent behaviour clearly and check the copy mapping once more",
        "> quoted text that is long enough to wrap several times over so we can see the repeated gutter behaviour clearly and check the copy mapping once more",
    ];
    for case in cases {
        let rendered = crate::tui::markdown::render_markdown_with_width(case, Some(40));
        let line = rendered
            .into_iter()
            .find(|line| line.width() > 40)
            .unwrap_or_else(|| panic!("case should render a line wider than 40: {case:?}"));
        let raw_width = unicode_width::UnicodeWidthStr::width(ui::line_plain_text(&line).as_str());

        let prepared = wrap_lines_with_map(
            vec![line],
            Vec::new(),
            &[],
            &[],
            &[],
            &[],
            40,
            &[],
            &[],
            &[],
        );
        let maps = prepared.wrapped_line_map.as_ref();

        assert!(maps.len() > 1, "case should wrap at width 40: {case:?}");
        assert_eq!(maps.first().expect("first row").start_col, 0, "{case:?}");
        assert_eq!(
            maps.last().expect("last row").end_col,
            raw_width,
            "last row must reach the end of the raw line: {case:?}"
        );
        for pair in maps.windows(2) {
            assert_eq!(
                pair[0].end_col, pair[1].start_col,
                "rows must tile the raw line without drift: {case:?}"
            );
        }
        for (row, offset) in prepared.wrapped_copy_offsets.iter().enumerate() {
            if row == 0 {
                assert_eq!(*offset, 0, "row 0 copies from the raw line start: {case:?}");
            } else {
                assert!(
                    *offset > 0,
                    "row {row} must skip the repeated prefix: {case:?}"
                );
            }
        }
    }
}

#[test]
fn wrapped_plain_line_borrows_simple_rows_and_joins_only_requested_spans() {
    let mut header = empty_prepared_messages();
    header.wrapped_lines = vec![Line::default(), Line::from(String::from("header  "))];
    let mut body = empty_prepared_messages();
    body.wrapped_lines = vec![Line::from(vec![
        Span::raw("│ "),
        Span::styled("界e", Style::default().fg(Color::Red)),
        Span::raw("\u{301}  "),
    ])];
    body.raw_plain_lines = Arc::new(vec!["界e\u{301}  ".to_string()]);
    let frame = PreparedChatFrame::from_sections(vec![
        (PreparedSectionKind::Header, Arc::new(header)),
        (PreparedSectionKind::Body, Arc::new(body)),
    ]);

    assert_eq!(frame.wrapped_plain_line_count(), 3);
    assert!(matches!(
        frame.wrapped_plain_line(0),
        Some(Cow::Borrowed(""))
    ));
    assert!(matches!(
        frame.wrapped_plain_line(1),
        Some(Cow::Borrowed("header  "))
    ));
    let row = frame.wrapped_plain_line(2).unwrap();
    assert!(matches!(row, Cow::Owned(_)));
    assert_eq!(row, "│ 界e\u{301}  ");
    assert_eq!(frame.raw_plain_line(0), Some("界e\u{301}  "));
    assert!(frame.wrapped_plain_line(3).is_none());
}

/// Every wrapped row must copy its visible content, without prefix drift.
#[test]
fn wrapped_copy_rows_match_visible_content_at_reported_widths() {
    fn check(prepared: PreparedMessages) {
        let prepared = Arc::new(prepared);
        let frame = PreparedChatFrame::from_single(prepared.clone());
        assert!(prepared.wrapped_lines.len() > 2);
        for (row, map) in prepared.wrapped_line_map.iter().enumerate() {
            let displayed = frame.wrapped_plain_line(row).unwrap();
            assert_eq!(displayed, ui::line_plain_text(&prepared.wrapped_lines[row]));
            let offset = prepared.wrapped_copy_offsets[row];
            let visible = ui::display_col_slice(
                &displayed,
                offset,
                unicode_width::UnicodeWidthStr::width(displayed.as_ref()),
            );
            let copied = ui::display_col_slice(
                &prepared.raw_plain_lines[map.raw_line],
                map.start_col,
                map.end_col,
            );
            assert_eq!(copied, visible, "row {row}, map {map:?}, offset {offset}");
        }
    }

    let text = "alpha bravo charlie delta echo foxtrot golf hotel india juliet ".repeat(8);
    for width in [40, 80, 120] {
        for prefix in ["1. ", "- ", "> "] {
            let markdown = format!("{prefix}{text}");
            let line = markdown::render_markdown_with_width(&markdown, Some(width as usize))
                .into_iter()
                .find(|line| line.width() > width as usize)
                .expect("long source line");
            check(wrap_lines(vec![line.clone()], &[], &[], &[], width));
            check(wrap_lines_with_map(
                vec![line],
                Vec::new(),
                &[],
                &[],
                &[],
                &[],
                width,
                &[],
                &[],
                &[],
            ));
        }

        let mut lines = Vec::new();
        let mut raws = Vec::new();
        let mut maps = Vec::new();
        let mut offsets = Vec::new();
        let mut users = Vec::new();
        push_user_prompt_lines(
            &mut lines,
            &mut raws,
            &mut maps,
            &mut offsets,
            &mut users,
            1,
            user_color(),
            &text,
            ratatui::layout::Alignment::Left,
        );
        check(wrap_lines_with_map(
            lines,
            raws,
            &maps,
            &offsets,
            &users,
            &[],
            width,
            &[],
            &[],
            &[],
        ));
    }
}

/// Regression coverage for issue #344: loading older compacted history above
/// an unchanged tail must be detected as a suffix match so scrolling to the
/// start of a long session reuses the prepared tail instead of re-rendering
/// the whole transcript per chunk.
#[test]
fn matching_suffix_len_detects_prepended_history() {
    use jcode_tui_messages::MessageBoundary;

    let old: Vec<DisplayMessage> = (0..4)
        .map(|i| DisplayMessage::system(format!("msg {i}")))
        .collect();

    // Base prepared from the old transcript: boundaries in transcript order.
    let base = PreparedMessages {
        wrapped_lines: Vec::new(),
        wrapped_copy_offsets: Arc::new(Vec::new()),
        raw_plain_lines: Arc::new(Vec::new()),
        wrapped_line_map: Arc::new(Vec::new()),
        wrapped_user_indices: Vec::new(),
        wrapped_user_prompt_starts: Vec::new(),
        wrapped_user_prompt_ends: Vec::new(),
        user_prompt_texts: Vec::new(),
        image_regions: Vec::new(),
        edit_tool_ranges: Vec::new(),
        copy_targets: Vec::new(),
        message_boundaries: old
            .iter()
            .map(|m| MessageBoundary {
                msg_hash: m.stable_cache_hash(),
                wrapped_len: 0,
                raw_len: 0,
                user_prompt_len: 0,
            })
            .collect(),
        mermaid_pending_epoch: None,
    };

    // New transcript: two older-history messages prepended, tail unchanged.
    let mut new_msgs: Vec<DisplayMessage> = vec![
        DisplayMessage::system("older history a"),
        DisplayMessage::system("older history b"),
    ];
    new_msgs.extend(old.iter().cloned());
    assert_eq!(matching_suffix_len(&base, &new_msgs), 4);

    // Changed tail: no suffix reuse.
    let mut changed = new_msgs.clone();
    changed.last_mut().unwrap().content = "edited".to_string();
    assert_eq!(matching_suffix_len(&base, &changed), 0);

    // Identical transcript: full suffix match.
    assert_eq!(matching_suffix_len(&base, &old), 4);
}

/// The prepared-header cache trades staleness for avoiding a bundle of disk
/// probes (auth files, goal JSON, skill overlay, update-channel stats) that
/// measured ~22ms for the auth probe alone. Its TTL is therefore sized for slow
/// background drift, which is only safe because credential changes are caught
/// by the signature instead. Guard that: a generation bump must be visible to
/// the signature so `/login` repaints on the next frame.
#[test]
fn auth_generation_change_invalidates_the_header_signature() {
    let before = crate::auth::auth_status_generation();
    crate::auth::bump_auth_status_generation_for_tests();
    let after = crate::auth::auth_status_generation();

    assert_ne!(
        before, after,
        "a credential change must bump the generation so the header signature \
         changes and the auth inventory repaints immediately"
    );
}

/// The TTL must stay sized to the underlying data rather than the frame rate.
/// A sub-second TTL reintroduces the bimodal cost this cache exists to remove:
/// every lapse pays a full disk-probe rebuild (p50 48ms in TUI_SLOW_FRAME logs)
/// to usually produce a byte-identical header.
#[test]
fn header_cache_ttl_is_not_sized_to_the_frame_rate() {
    assert!(
        HEADER_PREP_CACHE_TTL >= std::time::Duration::from_secs(5),
        "header TTL {HEADER_PREP_CACHE_TTL:?} is short enough to rebuild on a \
         render-loop cadence; user-visible changes are covered by the \
         signature, so the TTL should only bound slow background drift"
    );
}

#[test]
fn wrapping_a_streaming_reply_in_two_parts_matches_wrapping_it_whole() {
    let text = concat!(
        "## Heading\n\n",
        "A first paragraph that is long enough to wrap across several rows of a narrow pane, ",
        "with **bold** words and `code` in it.\n\n",
        "- a list item that also wraps onto a continuation row with a hanging indent\n",
        "- second item\n\n",
        "```rust\nfn main() { println!(\"a line of code long enough to need wrapping too\"); }\n```\n\n",
        "A closing paragraph, again long enough that it wraps onto more than one row here.\n",
    );
    for width in [20u16, 34, 80] {
        let md_lines = markdown::render_markdown_with_width(text, Some(width as usize - 4));
        for prefix_blank in [false, true] {
            let mut lines: Vec<Line<'static>> = Vec::new();
            if prefix_blank {
                lines.push(Line::from(""));
            }
            lines.extend(md_lines.iter().cloned());
            let whole = wrap_lines(lines.clone(), &[], &[], &[], width);
            for split in 1..lines.len() {
                let mut head = lines.clone();
                let tail = head.split_off(split);
                let joined = append_wrapped_tail(
                    &wrap_lines(head, &[], &[], &[], width),
                    wrap_lines(tail, &[], &[], &[], width),
                );
                let context = format!("width {width}, prefix_blank {prefix_blank}, split {split}");
                assert_eq!(joined.wrapped_lines, whole.wrapped_lines, "{context}");
                assert_eq!(
                    joined.wrapped_copy_offsets, whole.wrapped_copy_offsets,
                    "{context}"
                );
                assert_eq!(joined.raw_plain_lines, whole.raw_plain_lines, "{context}");
                let map = |prepared: &PreparedMessages| {
                    prepared
                        .wrapped_line_map
                        .iter()
                        .map(|m| (m.raw_line, m.start_col, m.end_col))
                        .collect::<Vec<_>>()
                };
                assert_eq!(map(&joined), map(&whole), "{context}");
                assert_eq!(
                    joined.image_regions.len(),
                    whole.image_regions.len(),
                    "{context}"
                );
                assert!(joined.wrapped_user_indices.is_empty() && joined.copy_targets.is_empty());
            }
        }
    }
}
