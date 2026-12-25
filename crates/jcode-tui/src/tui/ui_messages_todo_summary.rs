use super::*;

/// Saved sessions can say "finished" or "done". The card compares canonical names.
pub(super) fn canonicalize_statuses(todos: &mut [crate::todo::TodoItem]) {
    for todo in todos {
        if let Some(status) = crate::todo::canonical_todo_status(&todo.status) {
            todo.status = status.to_string();
        }
    }
}

/// Compact finished work by existing subgroup/lane, without inventing a new
/// plan title or repeating item text. Stage-spanning lanes share one strip.
pub(super) fn render_finished_todo_summary(
    todos: &[crate::todo::TodoItem],
    base_indent: &str,
    inner_width: usize,
    ungrouped_label: Option<&str>,
) -> Vec<Line<'static>> {
    let mut groups: Vec<(Option<String>, Vec<&crate::todo::TodoItem>)> = Vec::new();
    for todo in todos {
        let group = todo
            .group
            .as_deref()
            .map(|group| group.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|group| !group.is_empty());
        if let Some((_, items)) = groups.iter_mut().find(|(key, _)| *key == group) {
            items.push(todo);
        } else {
            groups.push((group, vec![todo]));
        }
    }
    if groups.is_empty() {
        groups.push((None, Vec::new()));
    }
    let has_groups = groups.iter().any(|(key, _)| key.is_some());
    groups.sort_by_key(|(key, _)| key.is_none());
    let fallback = if has_groups {
        Some("other")
    } else {
        ungrouped_label
    };
    // Share a display-cell column, not a character count. Leave room for the
    // completion mark and visible status dots even on narrow terminals.
    let label_column = groups
        .iter()
        .filter_map(|(group, _)| group.as_deref().or(fallback))
        .map(UnicodeWidthStr::width)
        .max()
        .unwrap_or(0)
        .min(inner_width.saturating_sub(5));
    groups
        .into_iter()
        .map(|(group, items)| {
            let label = group.as_deref().or(fallback);
            let mut spans = Vec::new();
            if let Some(label) = label {
                let cancelled =
                    !items.is_empty() && items.iter().all(|item| item.status == "cancelled");
                spans.push(Span::styled(
                    if cancelled { "○ " } else { "✓ " },
                    Style::default().fg(if cancelled {
                        todo_meta_color()
                    } else {
                        todo_score_color()
                    }),
                ));
                let label = super::super::truncate_line_with_ellipsis_to_width(
                    &Line::from(Span::styled(
                        label.to_string(),
                        Style::default().fg(todo_group_color()).bold(),
                    )),
                    label_column,
                );
                let label_width = label.width();
                spans.extend(label.spans);
                if !items.is_empty() && inner_width >= 5 {
                    spans.push(Span::raw(" ".repeat(label_column - label_width + 2)));
                }
            }
            let used: usize = spans.iter().map(|span| span.content.width()).sum();
            push_todo_status_pips(&mut spans, items, inner_width.saturating_sub(used));
            todo_card_line(spans, base_indent, inner_width)
        })
        .collect()
}

/// Kept separate from the lane rows so the completion age stays on the last
/// lane. The historical snapshot, not the current session, owns this list.
pub(super) fn push_future_directions(
    lines: &mut Vec<Line<'static>>,
    directions: &[crate::todo::FutureDirection],
    base_indent: &str,
    inner_width: usize,
) {
    use crate::todo::IntentRelevance;
    use jcode_tui_style::theme::{header_icon_color, info_color};

    if directions.is_empty() {
        return;
    }
    lines.push(todo_card_line(
        vec![Span::styled(
            "Future directions",
            Style::default().fg(header_icon_color()).bold(),
        )],
        base_indent,
        inner_width,
    ));
    let row = Style::default().fg(info_color());
    let column = directions
        .iter()
        .map(|d| d.relevance.as_str().width())
        .max()
        .unwrap_or(0);
    let compact = inner_width < column + 12;
    for direction in directions {
        // Status and relevance are independent: a necessary item can be
        // promoted or held, but its badge should look the same either way.
        let dot = if direction.promoted_in.is_some() {
            Span::styled("● ", row)
        } else if direction.relevance.actionable() {
            Span::styled("◌ ", Style::default().fg(todo_warning_color()))
        } else {
            Span::styled("○ ", row)
        };
        let color = match direction.relevance {
            IntentRelevance::Requested => todo_failure_color(),
            IntentRelevance::Necessary => rgb(245, 150, 65),
            IntentRelevance::Related => rgb(235, 210, 85),
            IntentRelevance::Optional => rgb(105, 205, 120),
        };
        let label = direction.relevance.as_str();
        let badge = if compact {
            format!("{label} ")
        } else {
            format!("[{label}]{}", " ".repeat(column - label.width() + 2))
        };
        let name = direction
            .name
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        lines.push(todo_card_line(
            vec![
                dot,
                Span::styled(badge, Style::default().fg(color).bold()),
                Span::styled(name, row),
            ],
            base_indent,
            inner_width,
        ));
    }
}

pub(super) fn todo_card_line(
    spans: Vec<Span<'static>>,
    base_indent: &str,
    inner_width: usize,
) -> Line<'static> {
    let mut prefixed = vec![Span::raw(base_indent.to_string())];
    prefixed.extend(spans);
    super::super::truncate_line_with_ellipsis_to_width(
        &Line::from(prefixed),
        inner_width.saturating_add(base_indent.width()),
    )
}

pub(super) fn todo_card_goal_for_group<'a>(
    goals: &'a [crate::todo::TodoGoal],
    group: Option<&str>,
) -> Option<&'a crate::todo::TodoGoal> {
    let key = group.map(str::trim).filter(|value| !value.is_empty());
    goals.iter().find(|goal| {
        goal.group
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            == key
    })
}
