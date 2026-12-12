//! Custom rendering for the late-MCP-tools `<system-reminder>` injection.
use super::*;

const MARKER: &str = "New MCP tools are available.";

/// Render the late MCP tool announcement as a compact, tool-colored card
/// instead of the generic system-message text.
pub(crate) fn render(msg: &DisplayMessage, width: u16) -> Option<Vec<Line<'static>>> {
    // Live events have already shed the wire tags. Restored messages may not have.
    let body = msg.content.trim();
    let body = body.strip_prefix("<system-reminder>").unwrap_or(body);
    let body = body
        .strip_suffix("</system-reminder>")
        .unwrap_or(body)
        .trim();
    if !body.starts_with(MARKER) {
        return None;
    }
    let mut servers: Vec<(String, Vec<String>)> = Vec::new();
    let mut more = 0usize;
    for line in body.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix("- mcp__") {
            let (name, metadata) = name.split_once(':').unwrap_or((name, ""));
            // Aliased dispatch names carry the original server and tool explicitly.
            let (server, tool) = metadata
                .trim()
                .strip_prefix("server: ")
                .and_then(|s| s.split_once("  tool: "))
                .and_then(|(server, tool)| Some((server, tool.split_whitespace().next()?)))
                .or_else(|| name.split_once("__"))
                .unwrap_or(("mcp", name));
            match servers.iter_mut().find(|(s, _)| s == server) {
                Some((_, tools)) => tools.push(tool.to_string()),
                None => servers.push((server.to_string(), vec![tool.to_string()])),
            }
        } else if let Some(rest) = line.strip_prefix("... and ") {
            more = rest
                .split_whitespace()
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
        }
    }
    let listed: usize = servers.iter().map(|(_, t)| t.len()).sum();
    let total = listed + more;
    if width == 0 {
        return Some(Vec::new());
    }
    let max = width.saturating_sub(4).max(1) as usize;
    let accent = jcode_tui_style::theme::tool_color();
    let dim = jcode_tui_style::theme::dim_color();
    let tokens = crate::util::estimate_tokens(body);
    let cost = Span::styled(
        format!("~{}", crate::util::format_approx_token_count(tokens)),
        token_cost_color(tokens),
    );
    let mut header = Line::from(vec![
        Span::styled("⊕ ", accent),
        Span::styled(
            format!("{total} new MCP tool{}", if total == 1 { "" } else { "s" }),
            Style::default().fg(accent).bold(),
        ),
    ]);
    let hint = Span::styled(" available via mcp search", dim);
    let separator = Span::styled(" · ", dim);
    let compact_width = header.width() + separator.width() + cost.width();
    if compact_width <= max {
        if compact_width + hint.width() <= max {
            header.push_span(hint);
        }
        header.push_span(separator);
        header.push_span(cost);
    }
    let mut lines = vec![truncate_line_with_ellipsis_to_width(&header, max)];
    for (i, (server, tools)) in servers.iter().enumerate() {
        let row = Line::from(vec![
            Span::styled(format!("  {server} "), accent),
            Span::styled(tools.join(", "), dim),
        ]);
        let suffix = if i + 1 == servers.len() && more > 0 {
            Line::from(Span::styled(format!(" +{more} more"), dim))
        } else {
            Line::default()
        };
        lines.push(truncate_line_preserving_suffix_to_width(&row, &suffix, max));
    }
    Some(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_mcp_announcement_fits_narrow_terminals() {
        let msg = DisplayMessage::system(
            "New MCP tools are available.\n\
             - mcp__alias: server: 工作  tool: read_files\n\
             - mcp__fs__a_very_long_tool_name_that_needs_clipping\n\
             ... and 542 more; use mcp action=search to find them.",
        );
        for width in 0..80 {
            let lines = render(&msg, width).unwrap();
            assert!(lines.iter().all(|line| line.width() <= usize::from(width)));
        }
        let lines = render(&msg, 40).unwrap();
        assert!(lines[0].to_string().contains("544 new MCP tools"));
        assert!(lines[1].to_string().contains("工作 read_files"));
        assert!(lines[2].to_string().ends_with("… +542 more"));
    }
}
