//! Custom rendering for the late-MCP-tools `<system-reminder>` injection.
use super::*;

const MARKER: &str = "New MCP tools are available.";

/// Render the late MCP tool announcement as a compact, tool-colored card
/// instead of the generic system-message text.
pub(crate) fn render(msg: &DisplayMessage, width: u16) -> Option<Vec<Line<'static>>> {
    if !msg.content.contains(MARKER) {
        return None;
    }
    let mut servers: Vec<(String, Vec<String>)> = Vec::new();
    let mut more = 0usize;
    for line in msg.content.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix("- mcp__") {
            let name = name.split(':').next().unwrap_or(name).trim();
            let (server, tool) = name.split_once("__").unwrap_or(("mcp", name));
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
    let max = width.saturating_sub(4).max(1) as usize;
    let accent = jcode_tui_style::theme::tool_color();
    let dim = jcode_tui_style::theme::dim_color();

    let mut lines = vec![Line::from(vec![
        Span::styled("⊕ ", Style::default().fg(accent)),
        Span::styled(
            format!("{total} new MCP tool{}", if total == 1 { "" } else { "s" }),
            Style::default().fg(accent).bold(),
        ),
        Span::styled(" available via mcp search", Style::default().fg(dim)),
    ])];
    for (i, (server, tools)) in servers.iter().enumerate() {
        let mut body = tools.join(", ");
        if i + 1 == servers.len() && more > 0 {
            body.push_str(&format!(" +{more} more"));
        }
        let prefix = format!("  {server} ");
        let budget = max.saturating_sub(UnicodeWidthStr::width(prefix.as_str()));
        if UnicodeWidthStr::width(body.as_str()) > budget {
            let mut cut = String::new();
            for ch in body.chars() {
                if UnicodeWidthStr::width(cut.as_str()) + 2 > budget {
                    break;
                }
                cut.push(ch);
            }
            body = format!("{}…", cut.trim_end());
        }
        lines.push(Line::from(vec![
            Span::styled(prefix, Style::default().fg(accent)),
            Span::styled(body, Style::default().fg(dim)),
        ]));
    }
    Some(lines)
}
