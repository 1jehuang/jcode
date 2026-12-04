#[test]
fn paste_removal_review_deleted_payload_cannot_rebind_a_later_paste() {
    let a = "A1\nA2\nA3\nA4\nA5";
    let b = "B1\nB2\nB3\nB4\nB5";
    let c = "C1\nC2\nC3\nC4\nC5";
    for replacement in ["", "replacement"] {
        let mut app = create_test_app();
        super::input::handle_text_paste(&mut app, a.into());
        super::input::insert_input_text(&mut app, " | ");
        let start = app.cursor_pos;
        super::input::handle_text_paste(&mut app, b.into());
        let original = app.input.clone();
        app.remember_input_undo_state();
        app.replace_input_range(start, app.input.len(), replacement);
        super::input::handle_text_paste(&mut app, c.into());
        assert_eq!(app.pasted_contents, vec![a, c]);
        assert_eq!(
            super::input::expand_paste_placeholders(&app, &app.input),
            format!("{a} | {replacement}{c}")
        );
        app.undo_input_change();
        assert_eq!(app.pasted_contents, vec![a]);
        app.undo_input_change();
        assert_eq!(app.input, original);
        assert_eq!(app.pasted_contents, vec![a, b]);
        let prepared = super::input::take_prepared_input(&mut app);
        assert_eq!(prepared.expanded, format!("{a} | {b}"));
    }
}

#[test]
fn paste_removal_review_repeated_paste_expansion_keeps_other_payloads() {
    let a = "A1\nA2\nA3\nA4\nA5";
    let b = "B1\nB2\nB3\nB4\nB5";
    let mut app = create_test_app();
    super::input::handle_text_paste(&mut app, a.into());
    super::input::insert_input_text(&mut app, " | ");
    super::input::handle_text_paste(&mut app, b.into());
    super::input::handle_text_paste(&mut app, b.into());
    assert_eq!(app.pasted_contents, vec![a]);
    let prepared = super::input::take_prepared_input(&mut app);
    assert_eq!(prepared.expanded, format!("{a} | {b}"));
}

#[test]
fn paste_removal_review_literal_markers_and_distinct_sizes_stay_literal() {
    let literal = "[pasted 5 lines] [image 1] | ";
    let a = "A1\nA2\nA3\nA4\nA5";
    let b = "B1\nB2\nB3\nB4\nB5\nB6";
    let c = "C1\nC2\nC3\nC4\nC5\nC6";
    let mut app = create_test_app();
    super::input::insert_input_text(&mut app, literal);
    super::input::handle_text_paste(&mut app, a.into());
    super::input::insert_input_text(&mut app, " | ");
    let start = app.cursor_pos;
    super::input::handle_text_paste(&mut app, b.into());
    app.remember_input_undo_state();
    app.remove_input_range(start, app.input.len());
    super::input::handle_text_paste(&mut app, c.into());
    let prepared = super::input::take_prepared_input(&mut app);
    assert_eq!(prepared.expanded, format!("{literal}{a} | {c}"));
    assert!(prepared.images.is_empty());
    let mut app = create_test_app();
    super::input::insert_input_text(&mut app, literal);
    super::input::handle_text_paste(&mut app, a.into());
    app.remove_input_range(0, "[pasted 5 lines]".len());
    assert_eq!(app.pasted_contents, vec![a]);
    assert!(app.pending_images.is_empty());
    let prepared = super::input::take_prepared_input(&mut app);
    assert_eq!(prepared.expanded, format!(" [image 1] | {a}"));
}

#[test]
fn paste_removal_review_partial_middle_label_cannot_shift_equal_size_payloads() {
    let a = "A1\nA2\nA3\nA4\nA5";
    let b = "B1\nB2\nB3\nB4\nB5";
    let c = "C1\nC2\nC3\nC4\nC5";
    let mut app = create_test_app();
    super::input::handle_text_paste(&mut app, a.into());
    super::input::insert_input_text(&mut app, " | ");
    let middle = app.cursor_pos;
    super::input::handle_text_paste(&mut app, b.into());
    super::input::insert_input_text(&mut app, " | ");
    super::input::handle_text_paste(&mut app, c.into());
    app.remember_input_undo_state();
    app.remove_input_range(middle, middle + 1);
    let prepared = super::input::take_prepared_input(&mut app);
    assert_eq!(prepared.expanded, format!("{a} | pasted 5 lines] | {c}"));
    assert_eq!(prepared.pasted_contents, vec![a, c]);
}

#[test]
fn paste_owner_literal_edits_before_and_after_keep_saved_text() {
    let payload = "A1\nA2\nA3\nA4\nA5";
    for before in [false, true] {
        for typed in [false, true] {
            let mut app = create_test_app();
            super::input::handle_text_paste(&mut app, payload.into());
            app.cursor_pos = if before { 0 } else { app.input.len() };
            let literal = if before {
                "[pasted 5 lines] | "
            } else {
                " | [pasted 5 lines]"
            };
            if typed {
                for character in literal.chars() {
                    app.handle_key(KeyCode::Char(character), KeyModifiers::NONE)
                        .unwrap();
                }
            } else {
                super::input::handle_text_paste(&mut app, literal.into());
            }
            let expected = if before {
                format!("{literal}{payload}")
            } else {
                format!("{payload}{literal}")
            };
            assert_eq!(
                super::input::expand_paste_placeholders(&app, &app.input),
                expected
            );
            app.cursor_pos = if before {
                "[pasted 5 lines]".len()
            } else {
                app.input.len()
            };
            app.handle_key(KeyCode::Backspace, KeyModifiers::NONE)
                .unwrap();
            let expected = if before {
                format!("[pasted 5 lines | {payload}")
            } else {
                format!("{payload} | [pasted 5 lines")
            };
            assert_eq!(
                super::input::take_prepared_input(&mut app).expanded,
                expected
            );
        }
    }
}

#[test]
fn paste_owner_delete_that_joins_a_literal_keeps_original_payload() {
    let payload = "A1\nA2\nA3\nA4\nA5";
    let mut app = create_test_app();
    super::input::handle_text_paste(&mut app, payload.into());
    super::input::insert_input_text(&mut app, " | [pasted 5 linesx]");
    app.cursor_pos = app.input.rfind('x').unwrap();
    app.handle_key(KeyCode::Delete, KeyModifiers::NONE).unwrap();
    let expected = format!("{payload} | [pasted 5 lines]");
    assert_eq!(
        super::input::expand_paste_placeholders(&app, &app.input),
        expected
    );
    app.undo_input_change();
    assert_eq!(
        super::input::expand_paste_placeholders(&app, &app.input),
        format!("{payload} | [pasted 5 linesx]")
    );
}

#[test]
fn paste_owner_replacement_and_payload_labels_remain_literal() {
    let a = "A1\n[pasted 6 lines]\nA3\nA4\nA5";
    let b = "B1\nB2\nB3\nB4\nB5\nB6";
    let mut app = create_test_app();
    super::input::handle_text_paste(&mut app, a.into());
    super::input::insert_input_text(&mut app, " | ");
    super::input::handle_text_paste(&mut app, b.into());
    let end = app.input.len();
    app.remember_input_undo_state();
    app.replace_input_range(end, end, " | [pasted 5 lines]");
    app.handle_key(KeyCode::Backspace, KeyModifiers::NONE)
        .unwrap();
    assert_eq!(
        super::input::take_prepared_input(&mut app).expanded,
        format!("{a} | {b} | [pasted 5 lines")
    );
}

fn paste_owner_image_gap_draft(another_paste: bool) -> (App, String) {
    let first = "A1\nliteral [image 1] [pasted 6 lines]\nA3\nA4\nA5";
    let second = "B1\nB2\nB3\nB4\nB5\nB6";
    let mut app = create_test_app();
    super::input::handle_text_paste(&mut app, first.into());
    if another_paste {
        super::input::insert_input_text(&mut app, " | ");
        super::input::handle_text_paste(&mut app, second.into());
    }
    super::input::insert_input_text(&mut app, " | [pasted 5 ");
    super::input_images::attach_image(&mut app, "image/png".into(), "aGk=".into());
    super::input::insert_input_text(&mut app, "lines]");
    let body = if another_paste {
        format!("{first} | {second}")
    } else {
        first.into()
    };
    (app, format!("{body} | [pasted 5 lines]"))
}

#[test]
fn paste_owner_image_gap_preparation_keeps_original_owners_and_literal_text() {
    for another_paste in [false, true] {
        let (mut app, expected) = paste_owner_image_gap_draft(another_paste);
        let raw = app.input.clone();
        let pastes = app.pasted_contents.clone();
        let prepared = super::input::take_prepared_input(&mut app);
        assert_eq!(prepared.raw_input, raw);
        assert_eq!(prepared.pasted_contents, pastes);
        assert_eq!(prepared.images, vec![("image/png".into(), "aGk=".into())]);
        assert_eq!(prepared.expanded, expected);
    }
}

#[test]
fn paste_owner_image_gap_replay_keeps_original_owners_and_literal_text() {
    for another_paste in [false, true] {
        let (mut app, expected) = paste_owner_image_gap_draft(another_paste);
        let prepared = super::input::take_prepared_input(&mut app);
        assert_eq!(prepared.expanded_raw_input(), expected);
    }
}

#[test]
fn paste_owner_image_gap_local_provider_payload_keeps_original_owners_and_literal_text() {
    for another_paste in [false, true] {
        let (mut app, expected) = paste_owner_image_gap_draft(another_paste);
        app.submit_input();
        let message = app.session.messages.last().unwrap();
        let text: String = message
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, expected);
        assert!(message.content.iter().any(|block| matches!(block, ContentBlock::Image { media_type, data } if media_type == "image/png" && data == "aGk=")));
    }
}

#[test]
fn repeated_paste_after_joined_label_preserves_replacement_position() {
    let a = "A1 long 界 payload\nA2 long payload\nA3 long payload\nA4 long payload\nA5 long payload\nA6 long payload";
    let b = "B1 different payload\nB2 different payload\nB3 different payload\nB4 different payload\nB5 different payload";
    let mut app = create_test_app();
    super::input::handle_text_paste(&mut app, a.into());
    for character in " | [pasted 6 ".chars() {
        app.handle_key(KeyCode::Char(character), KeyModifiers::NONE)
            .unwrap();
    }
    super::input::handle_text_paste(&mut app, b.into());
    for character in "lines]".chars() {
        app.handle_key(KeyCode::Char(character), KeyModifiers::NONE)
            .unwrap();
    }
    let expected = format!("{a} | [pasted 6 {b}lines]");
    assert_eq!(
        super::input::expand_paste_placeholders(&app, &app.input),
        expected
    );
    super::input::handle_text_paste(&mut app, b.into());
    assert_eq!(
        super::input::expand_paste_placeholders(&app, &app.input),
        expected,
        "repeated paste moved its saved text"
    );
    app.submit_input();
    let text: String = app
        .session
        .messages
        .last()
        .unwrap()
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, expected);
}
