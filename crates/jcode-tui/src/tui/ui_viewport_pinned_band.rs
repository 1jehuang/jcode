use super::*;

/// Measure the exact checklist rows before transcript packing changes its height.
pub(crate) fn for_chat(
    app: &dyn TuiState,
    area: Rect,
    fixed_height: u16,
    footer_height: u16,
    scrollbar: bool,
) -> (Vec<Line<'static>>, Option<usize>) {
    let width = area.width.saturating_sub(u16::from(scrollbar));
    let width = width.saturating_sub(super::super::left_aligned_content_inset(
        width,
        app.centered_mode(),
    ));
    pinned_todo_band_lines_with_footer(
        app,
        width,
        area.height.saturating_sub(fixed_height),
        footer_height,
    )
}

/// Checklist rows and task metadata above the composer.
#[cfg(test)]
pub(crate) fn pinned_todo_band_lines(
    app: &dyn TuiState,
    width: u16,
    viewport_height: u16,
) -> (Vec<Line<'static>>, Option<usize>) {
    pinned_todo_band_lines_with_footer(app, width, viewport_height, 0)
}

pub(crate) fn pinned_todo_band_lines_with_footer(
    app: &dyn TuiState,
    width: u16,
    viewport_height: u16,
    footer_height: u16,
) -> (Vec<Line<'static>>, Option<usize>) {
    let (mut lines, more) = todo_margins::pinned_todo_band_lines_with_footer(
        app.pinned_todos_payload(),
        app.pinned_todos_expanded(),
        app.diff_mode(),
        width,
        viewport_height,
        footer_height,
    );
    let mut more = more;
    if width > 0
        && !lines.is_empty()
        && let Some(row) = app.plan_balance_row()
    {
        let line = Line::from(vec![
            Span::raw("  "),
            Span::styled(
                "Plan bottleneck ".to_string(),
                Style::default().fg(ratatui::style::Color::Yellow),
            ),
            Span::styled(
                row.to_string(),
                Style::default().fg(super::super::dim_color()),
            ),
        ]);
        lines.insert(
            0,
            super::super::truncate_line_with_ellipsis_to_width(&line, width as usize),
        );
        more = more.map(|index| index + 1);
    }
    if width > 0
        && viewport_height >= 3
        && let Some(status) = app.justrust_status()
    {
        let color = match status.tone {
            crate::tui::justrust_status::Tone::Active => ratatui::style::Color::Cyan,
            crate::tui::justrust_status::Tone::Success => ratatui::style::Color::Green,
            crate::tui::justrust_status::Tone::Failure => ratatui::style::Color::Red,
        };
        let label_color = if status.own_session {
            ratatui::style::Color::Cyan
        } else {
            ratatui::style::Color::Magenta
        };
        let (label, rest) = status.text.split_once(' ').unwrap_or((&status.text, ""));
        let line = Line::from(vec![
            Span::raw("  "),
            Span::styled(label.to_owned(), Style::default().fg(label_color)),
            Span::styled(format!(" {rest}"), Style::default().fg(color)),
        ]);
        lines.push(super::super::truncate_line_with_ellipsis_to_width(
            &line,
            width as usize,
        ));
    }
    if width > 0
        && viewport_height >= 3
        && let Some(row) = app.sync_wait_ratio_row()
    {
        let label_color = match row.severity {
            crate::tui::sync_wait_ratio::Severity::Warning => ratatui::style::Color::Yellow,
            crate::tui::sync_wait_ratio::Severity::High => ratatui::style::Color::Red,
        };
        let line = Line::from(vec![
            Span::raw("  "),
            Span::styled(row.label.clone(), Style::default().fg(label_color)),
            Span::styled(
                row.detail.clone(),
                Style::default().fg(super::super::dim_color()),
            ),
        ]);
        lines.push(super::super::truncate_line_with_ellipsis_to_width(
            &line,
            width as usize,
        ));
    }
    (lines, more)
}
