// Purpose: Render the compact finished-todo summary grouped by lane.
use super::*;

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
