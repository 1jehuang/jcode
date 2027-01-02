fn five_lines(tag: &str) -> String {
    (1..=5).map(|n| format!("{tag}{n}\n")).collect()
}

#[test]
fn draft_paste_payload_containing_a_label_is_not_expanded_into() {
    let mut app = create_test_app();
    app.handle_paste(five_lines("a"));
    app.handle_paste(format!("[pasted 5 lines]\n{}", five_lines("b")));
    let expanded = crate::tui::app::input::take_prepared_input(&mut app).expanded;
    assert!(expanded.starts_with(&five_lines("a")), "{expanded}");
    assert!(expanded.contains("[pasted 5 lines]\nb1"), "{expanded}");
}

#[test]
fn draft_paste_before_an_identical_label_keeps_both_texts_in_order() {
    let mut app = create_test_app();
    app.handle_paste(five_lines("a"));
    app.cursor_pos = 0;
    app.handle_paste(five_lines("b"));
    let expanded = crate::tui::app::input::take_prepared_input(&mut app).expanded;
    assert_eq!(expanded, format!("{}{}", five_lines("b"), five_lines("a")));
}

#[test]
fn draft_typing_inside_a_paste_label_edits_the_saved_text_and_undo_restores_it() {
    let mut app = create_test_app();
    app.handle_paste(five_lines("a"));
    app.cursor_pos = 2;
    app.handle_key(KeyCode::Char('x'), KeyModifiers::NONE)
        .unwrap();
    assert_eq!(app.input, format!("{}x", five_lines("a")));
    app.undo_input_change();
    assert_eq!(app.input, "[pasted 5 lines]");
    let expanded = crate::tui::app::input::take_prepared_input(&mut app).expanded;
    assert_eq!(expanded, five_lines("a"));
}

#[test]
fn draft_undo_after_pasting_again_to_expand_restores_the_saved_text() {
    let mut app = create_test_app();
    app.handle_paste(five_lines("a"));
    app.handle_paste(five_lines("a"));
    assert_eq!(app.input, five_lines("a"));
    app.undo_input_change();
    assert_eq!(app.input, "[pasted 5 lines]");
    let expanded = crate::tui::app::input::take_prepared_input(&mut app).expanded;
    assert_eq!(expanded, five_lines("a"));
}

#[test]
fn draft_recovery_of_a_collapsed_paste_keeps_its_text() {
    let mut app = create_test_app();
    app.handle_paste(five_lines("a"));
    let prepared = crate::tui::app::input::take_prepared_input(&mut app);
    assert_eq!(prepared.recovery_text(), five_lines("a"));
}

#[test]
fn draft_history_search_sets_attachments_aside_until_cancelled() {
    let mut app = create_test_app();
    attach_test_image(&mut app);
    app.persisted_prompt_history = Some(vec!["old [image 1] prompt".to_string()]);
    app.open_prompt_history_search();
    app.handle_prompt_history_search_key(KeyCode::Char('o'), KeyModifiers::NONE);
    app.handle_prompt_history_search_key(KeyCode::Char('l'), KeyModifiers::NONE);
    assert_eq!(app.input, "old [image 1] prompt");
    assert!(app.pending_images.is_empty());
    app.handle_prompt_history_search_key(KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(app.input, "[image 1]");
    assert_eq!(app.pending_images.len(), 1);
}

#[test]
fn draft_incoming_image_and_transcript_close_history_search_first() {
    let mut app = create_test_app();
    attach_test_image(&mut app);
    app.open_prompt_history_search();
    super::input::attach_image(&mut app, "image/png".into(), "aGVsbG8=".into());
    assert!(app.prompt_history_search.is_none());
    assert_eq!(app.input, "[image 1][image 2]");
    assert_eq!(app.pending_images.len(), 2);

    app.open_prompt_history_search();
    crate::tui::app::remote::apply_transcript_event(
        &mut app,
        " spoken".to_string(),
        crate::protocol::TranscriptMode::Append,
    );
    assert!(app.prompt_history_search.is_none());
    assert_eq!(app.input, "[image 1][image 2] spoken");
    assert_eq!(app.pending_images.len(), 2);
}

#[test]
fn draft_reload_keeps_paste_text_and_the_draft_behind_history_search() {
    with_temp_jcode_home(|| {
        let mut app = create_test_app();
        app.handle_paste(five_lines("a"));
        attach_test_image(&mut app);
        app.open_prompt_history_search();
        app.save_input_for_reload("draft_reload_session");
        let restored = App::restore_input_for_reload("draft_reload_session").unwrap();
        assert_eq!(restored.input, "[pasted 5 lines][image 1]");
        assert_eq!(restored.pending_images.len(), 1);
        assert_eq!(restored.pasted_contents, [five_lines("a")]);
    });
}

#[test]
fn draft_accepting_a_suggestion_keeps_a_trailing_image() {
    let mut app = create_test_app();
    attach_test_image(&mut app);
    app.input = "/hel [image 1]".to_string();
    app.cursor_pos = 4;
    assert!(app.accept_selected_command_suggestion());
    assert!(app.input.ends_with(" [image 1]"), "{}", app.input);
}
