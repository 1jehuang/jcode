use super::*;

#[test]
fn single_line_notice_colors_token_cost_by_severity() {
    let msg = DisplayMessage::system("573 new MCP tools available via mcp (agentcard) · ~3.2k tok")
        .with_title("Context notification");
    let lines = render_system_message(&msg, 120, crate::config::DiffDisplayMode::Off);
    let token_span = lines[0]
        .spans
        .iter()
        .find(|span| span.content.as_ref() == "~3.2k tok")
        .expect("token span");
    assert_eq!(token_span.style.fg, Some(token_cost_color(3_200)));
    assert_ne!(token_cost_color(3_200), token_cost_color(100));
}

#[test]
fn late_mcp_announcement_renders_as_grouped_card() {
    let msg = DisplayMessage::system(
        "<system-reminder>\nNew MCP tools are available. Not in your tool list: mcp action=search (query: name) for the schema, then mcp action=call.\n- mcp__agentcard__add_funds\n- mcp__agentcard__buy\n... and 565 more; use mcp action=search to find them.\n</system-reminder>",
    );
    let lines = render_system_message(&msg, 80, crate::config::DiffDisplayMode::Off);
    let text: Vec<String> = lines.iter().map(extract_line_text).collect();
    assert_eq!(lines.len(), 2, "got: {text:?}");
    assert!(text[0].contains("567 new MCP tools"), "got: {text:?}");
    assert!(
        text[1].contains("agentcard add_funds, buy +565 more"),
        "got: {text:?}"
    );
    assert!(!text.join("\n").contains("system-reminder"));
}

#[test]
fn todo_adoption_reminder_fits_one_system_line() {
    assert_one_line_reminder(
        crate::todo::TODO_ADOPTION_NUDGE_MESSAGE,
        "Todo reminder: asked the agent to start a plan",
    );
}

#[test]
fn swarm_parallelism_reminder_fits_one_system_line() {
    assert_one_line_reminder(
        crate::todo::SWARM_PARALLELISM_NUDGE_MESSAGE,
        "Swarm reminder: can workers tackle some tasks in parallel?",
    );
}

fn assert_one_line_reminder(reminder: &str, expected: &str) {
    let summary = crate::todo::auto_poke_display_summary(reminder).expect("reminder summary");
    let msg = DisplayMessage::system(summary);
    for width in [12, 24, 80] {
        let lines = render_system_message(&msg, width, crate::config::DiffDisplayMode::Off);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].width() <= usize::from(width));
        if width == 80 {
            assert!(extract_line_text(&lines[0]).contains(expected));
        }
    }
}

#[test]
fn system_report_keeps_rows_that_start_with_an_issue_or_version_number() {
    let msg = DisplayMessage::system(
        "**Done**\n#123 fixed\n3.5 released\n1. first\n2. second\n# Heading\ntext",
    )
    .with_title("Context");
    let lines = crate::tui::app::tests::with_temp_jcode_home(|| {
        render_system_message(&msg, 80, crate::config::DiffDisplayMode::Off)
    });
    let rows: Vec<_> = lines
        .iter()
        .map(|line| extract_line_text(line).trim().to_string())
        .filter(|row| !row.is_empty())
        .collect();
    assert_eq!(
        rows,
        [
            "Done",
            "#123 fixed",
            "3.5 released",
            "1. first",
            "2. second",
            "Heading",
            "text"
        ]
    );
}
