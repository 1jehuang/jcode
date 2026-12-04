use super::*;
use jcode_tui_render::truncate_line_with_ellipsis_to_width as fit;
use ratatui::widgets::{Clear, Paragraph};

impl Dialog {
    pub fn desired_height(&self) -> u16 {
        let Some(view) = self.stack.last() else {
            return 0;
        };
        let body = if view.items.is_empty() {
            view.info.len()
                + view
                    .boxed
                    .as_ref()
                    .map_or(1, |(_, lines, _)| lines.len().max(1) + 1)
        } else {
            view.items.len() + 3
        };
        (body + 5).min(usize::from(u16::MAX)) as u16
    }

    pub fn render(&self, frame: &mut Frame, area: Rect) {
        let Some(view) = self.stack.last() else {
            return;
        };
        if area.is_empty() {
            return;
        }
        let width = usize::from(area.width);
        let height = usize::from(area.height);
        let dim = Style::default().fg(dim_color());
        let mut lines = Vec::new();
        if height >= 5 {
            lines.push(Line::from(Span::styled(
                "▔".repeat(width),
                Style::default().fg(accent_color()),
            )));
        }
        lines.push(Line::from(Span::styled(
            view.title.clone(),
            Style::default()
                .fg(accent_color())
                .add_modifier(Modifier::BOLD),
        )));
        let footer = usize::from(height >= 3);
        if height >= 6 && !view.subtitle.is_empty() {
            lines.push(Line::from(Span::styled(view.subtitle.clone(), dim)));
        }
        if height >= 5
            && let Some(status) = &self.status
        {
            lines.push(Line::from(Span::styled(
                tasks::single_line(status),
                Style::default().fg(warning_color()),
            )));
        }
        if height >= 6 && view.searchable {
            lines.push(Line::from(format!(
                "Search: {}",
                tasks::single_line(&view.filter)
            )));
        }
        let note_count = view
            .notes
            .len()
            .min(height.saturating_sub(lines.len() + footer + 2));
        let budget = height.saturating_sub(lines.len() + footer + note_count);
        if !view.items.is_empty() {
            let mut rows = Vec::new();
            let mut group = None;
            let mut selected_row = 0;
            for (index, item_index) in view.visible().into_iter().enumerate() {
                let item = &view.items[item_index];
                if budget >= 3 && item.group.as_ref() != group {
                    group = item.group.as_ref();
                    if let Some(group) = group {
                        rows.push(Line::from(Span::styled(group.clone(), dim)));
                    }
                }
                let selected = index == view.selected;
                if selected {
                    selected_row = rows.len();
                }
                let style = if selected {
                    Style::default()
                        .fg(accent_color())
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                let prefix = if view.numbered {
                    format!("{}{}. ", if selected { "› " } else { "  " }, index + 1)
                } else {
                    if selected { "› " } else { "  " }.to_string()
                };
                let mut spans = vec![Span::styled(prefix, style)];
                if let Some(tone) = item.icon {
                    spans.push(Span::styled(
                        format!("{} ", tone.glyph()),
                        Style::default().fg(tone.color()),
                    ));
                }
                let meta = item
                    .meta
                    .iter()
                    .filter(|part| !part.is_empty())
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" · ");
                let prefix = Line::from(spans.clone()).width();
                let meta_width = unicode_width::UnicodeWidthStr::width(meta.as_str());
                let show_meta = !meta.is_empty() && prefix + meta_width + 2 < width;
                let label_width =
                    width.saturating_sub(prefix + if show_meta { meta_width + 1 } else { 0 });
                spans.extend(
                    fit(
                        &Line::from(Span::styled(item.label.clone(), style)),
                        label_width,
                    )
                    .spans,
                );
                if show_meta {
                    let used = Line::from(spans.clone()).width();
                    spans.push(Span::raw(
                        " ".repeat(width.saturating_sub(used + meta_width)),
                    ));
                    spans.push(Span::styled(meta, dim));
                }
                rows.push(Line::from(spans));
            }
            let start = selected_row.saturating_sub(budget.saturating_sub(1));
            lines.extend(rows.into_iter().skip(start).take(budget));
        } else {
            let mut body = Vec::new();
            for (label, value) in &view.info {
                body.push(Line::from(vec![
                    Span::styled(format!("{label}: "), dim),
                    Span::raw(tasks::single_line(value)),
                ]));
            }
            if let Some((title, output, empty)) = &view.boxed {
                body.push(Line::from(Span::styled(title.clone(), dim)));
                if output.is_empty() {
                    body.push(Line::from(Span::styled(empty.clone(), dim)));
                } else {
                    body.extend(
                        output
                            .iter()
                            .map(|line| Line::from(tasks::output_line(line))),
                    );
                }
            }
            if body.is_empty() {
                body.push(Line::from(Span::styled(view.empty.clone(), dim)));
            }
            let start = if view.boxed.is_some() {
                body.len().saturating_sub(budget)
            } else {
                0
            };
            lines.extend(body.into_iter().skip(start).take(budget));
        }
        lines.extend(
            view.notes
                .iter()
                .take(note_count)
                .map(|note| Line::from(Span::styled(tasks::single_line(note), dim))),
        );
        if footer > 0 {
            while lines.len() < height - 1 {
                lines.push(Line::from(""));
            }
            let hint = match view.route {
                Route::Tasks => "↑/↓ select · Enter details · x stop · Esc close",
                Route::TaskShell(_) => "x stop · Esc back",
                Route::TaskAgent(_) => "Enter open agent · x stop · Esc back",
                Route::RewindList => "↑/↓ select · type to search · Enter choose · Esc close",
                Route::RewindModes(_) => "↑/↓ select · Enter restore · Esc back",
            };
            lines.push(Line::from(Span::styled(
                hint,
                dim.add_modifier(Modifier::ITALIC),
            )));
        }
        let lines: Vec<_> = lines
            .into_iter()
            .take(height)
            .map(|line| fit(&line, width))
            .collect();
        frame.render_widget(Clear, area);
        frame.render_widget(Paragraph::new(lines), area);
    }
}
