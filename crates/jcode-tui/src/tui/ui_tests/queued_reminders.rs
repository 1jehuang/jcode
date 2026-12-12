use super::*;

#[test]
fn auto_poke_reminders_stay_out_of_visible_prompt_queue() {
    let reminder =
        "You have 4 incomplete todos. Keep working on them.\nActionable todos:\n- \"Finish work\"";
    assert!(crate::todo::is_auto_poke_message(reminder));
    for user_prompt in [None, Some("my queued followup")] {
        let mut app = TestState {
            queued_messages: vec![reminder.into()],
            ..Default::default()
        };
        if let Some(prompt) = user_prompt {
            app.queued_messages.push(prompt.into());
        }
        assert_eq!(
            input_ui::pending_prompt_count(&app),
            usize::from(user_prompt.is_some())
        );
        let previews = input_ui::pending_queue_preview(&app);
        assert_eq!(previews.len(), usize::from(user_prompt.is_some()));
        assert!(
            previews
                .iter()
                .all(|line| !line.contains("incomplete todos"))
        );

        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 4)).unwrap();
        terminal
            .draw(|frame| {
                input_ui::draw_queued(frame, &app, frame.area(), 37);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
        assert!(!text.contains("incomplete todos"));
        if let Some(prompt) = user_prompt {
            assert!(text.contains(prompt));
        }
        // Hiding presentation must not consume the pending continuation.
        assert_eq!(app.queued_messages[0], reminder);
    }
}

#[test]
fn queued_preview_shares_the_input_row() {
    let app = TestState {
        input: "draft".into(),
        queued_messages: vec!["next task".into(), "later".into()],
        ..Default::default()
    };
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 24)).unwrap();
    terminal.draw(|frame| draw(frame, &app)).unwrap();
    let rows: Vec<String> = terminal
        .backend()
        .buffer()
        .content
        .chunks(100)
        .map(|cells| cells.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect();
    let idx = rows
        .iter()
        .position(|row| row.contains("draft"))
        .expect("draft input");
    // The queue preview shares the input row, right-aligned beside it.
    let row = &rows[idx];
    assert!(row.contains("next task +1"), "{}", row);
    let draft_end = row.find("draft").map(|p| p + "draft".len());
    let preview_start = row.find("next task");
    assert!(
        draft_end
            .zip(preview_start)
            .is_some_and(|(end, start)| start >= end),
        "queue preview overlaps the input text: {}",
        row
    );
}

#[test]
fn queued_messages_keep_hint_visible_on_the_shared_row() {
    let app = TestState {
        input: "follow-up".into(),
        queued_messages: vec!["queued task".into()],
        status: ProcessingStatus::Thinking(std::time::Instant::now()),
        ..Default::default()
    };
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 24)).unwrap();
    terminal.draw(|frame| draw(frame, &app)).unwrap();
    let rows: Vec<String> = terminal
        .backend()
        .buffer()
        .content
        .chunks(100)
        .map(|cells| cells.iter().map(|cell| cell.symbol()).collect::<String>())
        .collect();
    let idx = rows
        .iter()
        .position(|row| row.contains("follow-up"))
        .expect("draft input");
    // The queue preview shares the input row, right-aligned beside the typed
    // text, and the Ctrl/Cmd+Enter hint stays visible without overlapping it.
    let shared = &rows[idx];
    assert!(shared.contains("queued task"), "{}", shared);
    assert!(
        shared.contains("Ctrl/Cmd+Enter to queue"),
        "hint hidden on shared row: {}",
        shared
    );
    let preview_start = shared.find("queued task");
    let hint_end = shared
        .find("Ctrl/Cmd+Enter")
        .map(|p| p + "Ctrl/Cmd+Enter to queue".len());
    assert!(
        preview_start
            .zip(hint_end)
            .is_some_and(|(start, end)| start >= end),
        "hint overlaps the queue preview: {}",
        shared
    );
}
