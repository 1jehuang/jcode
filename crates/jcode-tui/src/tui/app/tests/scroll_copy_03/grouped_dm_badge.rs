use super::*;

#[test]
fn test_grouped_dm_badge_expands_all_and_any_expanded_badge_collapses_run() {
    let _render_lock = scroll_render_test_lock();
    let mut app = create_test_app();
    app.display_messages = vec![
        DisplayMessage::user("hi"),
        DisplayMessage::swarm(
            "DM from sheep",
            jcode_tui_messages::encode_collapsible_swarm_content(
                "First preview",
                "First private agent message.",
            ),
        ),
        DisplayMessage::swarm("DM from fox", "Second private agent message."),
    ];
    app.bump_display_messages_version();
    app.scroll_offset = 0;
    app.auto_scroll_paused = false;
    app.is_processing = false;
    app.status = ProcessingStatus::Idle;
    app.session.short_name = Some("test".to_string());
    let backend = ratatui::backend::TestBackend::new(90, 30);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    let collapsed = render_and_snap(&app, &mut terminal);
    assert!(!collapsed.contains("private agent message"), "{collapsed}");

    let buffer = terminal.backend().buffer();
    let area = *buffer.area();
    let mut badges = Vec::new();
    for row in 0..area.height {
        for col in 0..area.width {
            if buffer[(col, row)].symbol() == "⊞" {
                badges.push((col, row));
            }
        }
    }
    assert_eq!(badges.len(), 1, "adjacent DMs share one badge: {collapsed}");
    let dm_row = collapsed
        .lines()
        .find(|line| line.contains("DMs ·"))
        .unwrap();
    assert_eq!(dm_row.matches(" tok").count(), 1, "{collapsed}");
    let (column, row) = badges[0];
    for col in (0..area.width).filter(|&col| col != column) {
        assert!(
            !app.try_toggle_swarm_expand_at(col, row),
            "only the shared badge at {column} should expand DMs, not column {col}"
        );
    }
    assert!(app.try_toggle_swarm_expand_at(column, row));
    for message in &app.display_messages[1..] {
        assert!(
            jcode_tui_messages::parse_collapsible_swarm_content(&message.content)
                .is_some_and(|parsed| parsed.expanded)
        );
    }
    let expanded = render_and_snap(&app, &mut terminal);
    assert!(
        expanded.contains("Second private agent message"),
        "{expanded}"
    );
    assert!(
        expanded.contains("First private agent message"),
        "{expanded}"
    );

    let buffer = terminal.backend().buffer();
    let mut collapse_badges = Vec::new();
    for row in 0..area.height {
        for col in 0..area.width {
            if buffer[(col, row)].symbol() == "⊟" {
                collapse_badges.push((col, row));
            }
        }
    }
    assert_eq!(collapse_badges.len(), 2, "{expanded}");
    // The second card's badge must fold the entire consecutive expanded run,
    // not just the selected card or the suffix starting at that card.
    let (column, row) = collapse_badges[1];
    assert!(app.try_toggle_swarm_expand_at(column, row));
    for message in &app.display_messages[1..] {
        assert!(
            jcode_tui_messages::parse_collapsible_swarm_content(&message.content)
                .is_some_and(|parsed| !parsed.expanded)
        );
    }
    let collapsed_again = render_and_snap(&app, &mut terminal);
    assert!(
        !collapsed_again.contains("private agent message"),
        "{collapsed_again}"
    );
    assert_eq!(collapsed_again.matches('⊞').count(), 1, "{collapsed_again}");
}

/// End-to-end: a swarm notification carrying a sender-provided tldr renders
/// collapsed (shared token row + `⊞` badge, body hidden) through a REAL draw,
/// and a left click on the badge expands it in place (body visible, `⊟`
/// badge). Exercises the full path: collapsible encoding -> body render ->
/// live copy-viewport snapshot -> `swarm_expand_target_from_screen` ->
/// `toggle_swarm_message_expand`.
#[test]
fn test_click_on_swarm_expand_badge_toggles_tldr_collapse() {
    let _render_lock = scroll_render_test_lock();
    let mut app = create_test_app();

    let body = "The flaky test was caused by a race in the setup helper. \
                I rewrote it to use a barrier and verified 200 consecutive runs pass.";
    let content =
        jcode_tui_messages::encode_collapsible_swarm_content("fixed the flaky test", body);
    app.display_messages = vec![
        DisplayMessage::user("hi"),
        DisplayMessage::swarm("DM from sheep", content),
    ];
    app.bump_display_messages_version();
    app.scroll_offset = 0;
    app.auto_scroll_paused = false;
    app.is_processing = false;
    app.status = ProcessingStatus::Idle;
    app.session.short_name = Some("test".to_string());

    let backend = ratatui::backend::TestBackend::new(90, 30);
    let mut terminal = ratatui::Terminal::new(backend).expect("failed to create test terminal");

    let collapsed = render_and_snap(&app, &mut terminal);
    assert!(
        collapsed.contains("tok") && !collapsed.contains("fixed the flaky test"),
        "collapsed DM must show only token usage:\n{collapsed}"
    );
    assert!(
        collapsed.contains("⊞"),
        "collapsed card must show the expand badge:\n{collapsed}"
    );
    assert!(
        !collapsed.contains("race in the setup helper"),
        "collapsed card must hide the body:\n{collapsed}"
    );

    // Locate the badge in the real frame buffer and click its first cell.
    let buf = terminal.backend().buffer();
    let area = *buf.area();
    let mut badge: Option<(u16, u16)> = None;
    'rows: for row in 0..area.height {
        let mut line = String::new();
        for col in 0..area.width {
            line.push_str(buf[(col, row)].symbol());
        }
        if let Some(byte) = line.find("⊞") {
            let col = line[..byte].chars().count() as u16;
            badge = Some((col, row));
            break 'rows;
        }
    }
    let (badge_col, badge_row) = badge.expect("expand badge must be visible in the frame");

    let click = |app: &mut App, col: u16, row: u16| {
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
    };

    // Neither the token text nor the blank space after the badge is a button.
    for col in [badge_col - 6, badge_col + 1] {
        click(&mut app, col, badge_row);
        assert!(
            jcode_tui_messages::parse_collapsible_swarm_content(&app.display_messages[1].content)
                .is_some_and(|parsed| !parsed.expanded),
            "click at {col} outside the badge at {badge_col} must not expand the card"
        );
    }

    click(&mut app, badge_col, badge_row);
    let parsed =
        jcode_tui_messages::parse_collapsible_swarm_content(&app.display_messages[1].content)
            .expect("content stays collapsible after toggle");
    assert!(parsed.expanded, "badge click must expand the card");
    assert_eq!(
        app.status_notice(),
        Some("Swarm message expanded".to_string())
    );

    let expanded = render_and_snap(&app, &mut terminal);
    assert!(
        expanded.contains("race in the setup helper"),
        "expanded card must show the body:\n{expanded}"
    );
    assert!(
        expanded.contains("⊟"),
        "expanded card must show the collapse badge:\n{expanded}"
    );

    // Click the collapse badge to fold it back down.
    let buf = terminal.backend().buffer();
    let area = *buf.area();
    let mut collapse_badge: Option<(u16, u16)> = None;
    'rows2: for row in 0..area.height {
        let mut line = String::new();
        for col in 0..area.width {
            line.push_str(buf[(col, row)].symbol());
        }
        if let Some(byte) = line.find("⊟") {
            let col = line[..byte].chars().count() as u16;
            collapse_badge = Some((col, row));
            break 'rows2;
        }
    }
    let (collapse_col, collapse_row) =
        collapse_badge.expect("collapse badge must be visible in the frame");
    click(&mut app, collapse_col + 1, collapse_row);
    assert!(
        jcode_tui_messages::parse_collapsible_swarm_content(&app.display_messages[1].content)
            .is_some_and(|parsed| parsed.expanded),
        "click right of the badge must not collapse the card"
    );
    click(&mut app, collapse_col, collapse_row);
    assert!(
        jcode_tui_messages::parse_collapsible_swarm_content(&app.display_messages[1].content)
            .is_some_and(|parsed| !parsed.expanded),
        "collapse badge click must fold the card back down"
    );
}
