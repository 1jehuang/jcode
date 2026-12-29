use super::*;
use ratatui::backend::TestBackend;

/// The pinned Overview band narrows transcript rows only while the render
/// pass actually places the panel. A short conversation packs the messages
/// area to a few rows, placement rejects the panel below its minimum height,
/// and a still-reserved band would wrap the transcript around a panel that is
/// never drawn. Verify that a short transcript renders at full width (no
/// phantom band reserve) while a tall transcript keeps the pinned HUD and
/// its narrow wrap.
#[test]
fn short_transcript_does_not_wrap_around_an_unplaced_pinned_overview() {
    let _env = crate::storage::lock_test_env();
    let _lock = viewport_snapshot_test_lock();
    crate::tui::ui::clear_test_render_state_for_tests();
    info_widget::clear_widget_placements_for_tests();

    let widget_data = info_widget::InfoWidgetData {
        model: Some("pinned-model".into()),
        session_name: Some("short session".into()),
        context_limit: Some(200_000),
        observed_context_tokens: Some(12500),
        provider_name: Some("openai".into()),
        usage_info: Some(info_widget::UsageInfo {
            provider: info_widget::UsageProvider::OpenAI,
            available: true,
            ..Default::default()
        }),
        dual_git_info: Some(info_widget::DualGitInfo::default()),
        overview_pinned: true,
        ..Default::default()
    };

    let screen_for = |height: u16, prompt: &str| -> Vec<String> {
        crate::tui::ui::clear_test_render_state_for_tests();
        info_widget::clear_widget_placements_for_tests();
        // Without the override the first render in this process reads the
        // developer's real ~/.jcode/last_seen_changelog and draws the Updates
        // box above the messages area, interleaving its rows with the prompt
        // and making the row assertions order-dependent.
        let _changelog =
            crate::tui::ui::header::scoped_unseen_changelog_entries_override_for_tests(Vec::new());
        let state = TestState {
            info_widget_data: widget_data.clone(),
            display_messages: vec![DisplayMessage::user(prompt)],
            messages_version: 1,
            ..Default::default()
        };
        let mut terminal = Terminal::new(TestBackend::new(100, height)).unwrap();
        terminal.draw(|frame| draw(frame, &state)).unwrap();
        let buf = terminal.backend().buffer();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect()
    };

    // Short conversation: the packed messages area is a few rows, placement
    // cannot host the panel, so the transcript must render at full width.
    // The prompt may wrap across the small area, but its text stays present.
    let prompt = "A short prompt that spans most of the wide row without wrapping";
    let short_rows = screen_for(9, prompt);
    let short_screen = short_rows.join("\n");
    assert!(
        short_screen.contains("A short prompt that spans most of the wide row"),
        "short transcript lost its prompt:\n{short_screen}"
    );
    // The panel is not drawn, so no mcp/session HUD rows appear either.
    assert!(
        !short_screen.contains("short session"),
        "unplaced panel must not draw:\n{short_screen}"
    );

    // Tall conversation: the messages area hosts the pinned HUD, which draws
    // top-right, the transcript keeps working, and a right-side dock may
    // legally seat below the pin at full width. The prompt rows re-wrap
    // narrow beside the band and interleave with dock chrome on the same
    // visual row, so assert the prompt text per row instead of against the
    // flattened whole-buffer string.
    let tall_rows = screen_for(40, prompt);
    let prompt_words: Vec<&str> = prompt.split(' ').collect();
    let mut found_prefix = false;
    let mut found_suffix = false;
    for row in &tall_rows {
        let trimmed = row.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.contains(prompt_words[0])
            && trimmed.contains(prompt_words[1])
            && trimmed.contains(prompt_words[2])
        {
            found_prefix = true;
        }
        if trimmed.contains("without wrapping") {
            found_suffix = true;
        }
    }
    assert!(
        found_prefix,
        "tall transcript lost the start of its prompt:\n{}",
        tall_rows.join("\n")
    );
    assert!(
        found_suffix,
        "tall transcript lost the tail of its prompt:\n{}",
        tall_rows.join("\n")
    );
}

/// Scrolling mode keeps the pinned Overview band reserved even when the
/// composer and status rows leave the messages area shorter than the
/// panel's own minimum height. Placement then rejects the panel, but the
/// transcript still wraps around the reserved band, leaving an empty column
/// beside the conversation. Verify a scrolling short viewport drops the band:
/// the prompt renders at full width and no phantom column is reserved.
#[test]
fn scrolling_short_viewport_does_not_wrap_around_an_unplaced_pinned_overview() {
    let _env = crate::storage::lock_test_env();
    let _lock = viewport_snapshot_test_lock();
    crate::tui::ui::clear_test_render_state_for_tests();
    info_widget::clear_widget_placements_for_tests();

    let widget_data = info_widget::InfoWidgetData {
        model: Some("pinned-model".into()),
        session_name: Some("scroll session".into()),
        context_limit: Some(200_000),
        observed_context_tokens: Some(12500),
        provider_name: Some("openai".into()),
        usage_info: Some(info_widget::UsageInfo {
            provider: info_widget::UsageProvider::OpenAI,
            available: true,
            ..Default::default()
        }),
        dual_git_info: Some(info_widget::DualGitInfo::default()),
        overview_pinned: true,
        ..Default::default()
    };

    let screen_for = |height: u16, prompt: &str| -> Vec<String> {
        crate::tui::ui::clear_test_render_state_for_tests();
        info_widget::clear_widget_placements_for_tests();
        let _changelog =
            crate::tui::ui::header::scoped_unseen_changelog_entries_override_for_tests(Vec::new());
        let state = TestState {
            info_widget_data: widget_data.clone(),
            display_messages: vec![DisplayMessage::user(prompt)],
            messages_version: 1,
            ..Default::default()
        };
        let mut terminal = Terminal::new(TestBackend::new(100, height)).unwrap();
        terminal.draw(|frame| draw(frame, &state)).unwrap();
        let buf = terminal.backend().buffer();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect()
    };

    // A long prompt forces scrolling on a short terminal, while the composer
    // and status rows leave the messages area under the Overview minimum (8).
    let prompt = "word ".repeat(60);
    let rows = screen_for(9, &prompt);
    let screen = rows.join("\n");
    // The band is dropped, so the transcript renders at full width: a
    // full-width row reaches the right edge instead of stopping at the
    // reserved column.
    assert!(
        screen.contains("word word word"),
        "scrolling short viewport lost its prompt:\n{screen}"
    );
    // The panel is not drawn on a messages area this short.
    assert!(
        !screen.contains("scroll session"),
        "unplaceable panel must not draw on a scrolling short viewport:\n{screen}"
    );

    // Sanity: a taller scrolling viewport still hosts the panel, so the fix
    // did not silently kill the pinned HUD in scroll mode.
    let rows = screen_for(40, &prompt);
    let screen = rows.join("\n");
    assert!(
        screen.contains("scroll session"),
        "tall scrolling viewport must still draw the pinned panel:\n{screen}"
    );
}
