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
fn rate_limit_retry_notice_keeps_upstream_response_multiline() {
    // The retry notice carries the countdown plus the full upstream 429
    // response. It must render as several rows with the headers and reason
    // visible, not folded into one clipped row.
    let content = format!(
        "⏳ Rate limit hit. Will auto-retry in 30 seconds...\nOpenAI-compatible chat request failed\n  status: 429 Too Many Requests\n  headers: retry-after: 30, x-ratelimit-remaining: 0\n  response: {{\"error\":{{\"code\":429,\"message\":\"Rate limit exceeded\"}}}}"
    );
    let msg = DisplayMessage::system(content).with_title("Account router");
    let lines = render_system_message(&msg, 100, crate::config::DiffDisplayMode::Off);
    let text: Vec<String> = lines.iter().map(extract_line_text).collect();
    let joined = text.join("\n");
    assert!(lines.len() > 1, "must render multiline, got: {text:?}");
    assert!(
        joined.contains("Will auto-retry in 30 seconds"),
        "got: {joined}"
    );
    assert!(
        joined.contains("retry-after: 30"),
        "headers must stay visible: {joined}"
    );
    assert!(
        joined.contains("Rate limit exceeded"),
        "upstream reason must stay visible: {joined}"
    );
    for line in &lines {
        assert!(line.width() <= 100, "line exceeds width: {}", line.width());
    }
}
