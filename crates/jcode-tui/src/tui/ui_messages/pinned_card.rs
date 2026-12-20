//! The pinned plan is a live snapshot, not a new transcript message every tick.
use super::*;

pub(super) struct PinnedCard {
    width: u16,
    collapsed_budget: Option<usize>,
    palette: jcode_tui_style::Palette,
    rows: Arc<Vec<Line<'static>>>,
}

pub(super) fn fit_rows(mut rows: Vec<Line<'static>>, width: u16) -> Vec<Line<'static>> {
    for row in &mut rows {
        if row.width() > usize::from(width) {
            *row = super::super::truncate_line_with_ellipsis_to_width(row, usize::from(width));
        }
    }
    rows
}

/// Every distinct named lane has at least one row even in the staged grid.
/// Stop after the first few names instead of laying out a long plan twice
/// just to decide whether to prioritize active work.
fn definitely_overflows(payload: &TodoCardPayload, budget: usize) -> bool {
    if payload.todos.len() <= budget {
        return false;
    }
    let mut groups = std::collections::HashSet::new();
    for todo in &payload.todos {
        if let Some(name) = todo.group.as_deref().map(str::trim)
            && !name.is_empty()
            && groups.insert(name)
            && groups.len() > budget
        {
            return true;
        }
    }
    !crate::todo::stages::has_stages(payload.todos.iter())
}

pub(in crate::tui::ui) fn project_pinned_todo_card<R>(
    content: &str,
    width: u16,
    diff_mode: crate::config::DiffDisplayMode,
    collapsed_budget: Option<usize>,
    project: impl FnOnce(&[Line<'static>]) -> R,
) -> R {
    let palette = jcode_tui_style::palette();
    let (payload, cached) = TODO_PAYLOAD_CACHE.with_borrow_mut(|cache| {
        let payload = cache.get(content);
        let rows = cache
            .pinned
            .as_ref()
            .filter(|card| {
                card.width == width
                    && card.collapsed_budget == collapsed_budget
                    && card.palette == palette
            })
            .map(|card| card.rows.clone());
        (payload, rows)
    });
    if let Some(rows) = cached {
        return project(&rows);
    }
    let Some(payload) = payload else {
        // Malformed plans keep the normal context-sensitive markdown fallback.
        let mut msg = DisplayMessage::todos(content.to_owned());
        msg.title = Some("Pinned todos".into());
        return project(&fit_rows(
            render_system_message(&msg, width, diff_mode),
            width,
        ));
    };
    let overflow = collapsed_budget.filter(|&limit| definitely_overflows(&payload, limit));
    let mut rows = render_todo_card(&payload, width, false, overflow);
    if overflow.is_none() && collapsed_budget.is_some_and(|limit| rows.len() > limit) {
        rows = render_todo_card(&payload, width, false, collapsed_budget);
    }
    let rows = Arc::new(fit_rows(rows, width));
    TODO_PAYLOAD_CACHE.with_borrow_mut(|cache| {
        if let Some((_, Some(current))) = &cache.entry
            && Arc::ptr_eq(current, &payload)
        {
            cache.pinned = Some(PinnedCard {
                width,
                collapsed_budget,
                palette,
                rows: rows.clone(),
            });
        }
    });
    project(&rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_todo_collapsed_rows_match_full_priority_render_including_extra_rows() {
        let mut todos = Vec::new();
        for i in 0..32 {
            let mut todo = crate::todo::TodoItem {
                id: format!("task-{i}"),
                content: format!("驗證 task {i}"),
                stage: Some(if i == 0 { 1 } else { 2 }),
                group: Some(format!("lane{}", i / 2)),
                status: if i == 31 { "in_progress" } else { "pending" }.into(),
                ..Default::default()
            };
            if i == 23 {
                todo.requires_user_auth = Some(crate::todo::TodoUserAuth {
                    reason: "Approval required".into(),
                });
            }
            if i == 28 {
                todo.lane_after = Some(vec!["task-0".into()]);
            }
            todos.push(todo);
        }
        let payload = TodoCardPayload {
            todos,
            ..Default::default()
        };
        for width in [16, 40, 100] {
            let full = render_todo_card(&payload, width, false, Some(usize::MAX));
            for budget in [2, 3, 7, 12] {
                let collapsed = render_todo_card(&payload, width, false, Some(budget));
                assert_eq!(collapsed.len(), full.len());
                assert_eq!(collapsed[..budget - 1], full[..budget - 1]);
            }
        }
    }

    #[test]
    fn pinned_todo_cache_tracks_same_length_edits_width_and_expansion() {
        let plan = serde_json::json!({"todos": (0..32).map(|i| serde_json::json!({
            "id": format!("task-{i}"), "content": format!("Validate task {i}"),
            "stage": 1, "group": format!("lane{i}"), "priority": "high",
            "status": if i == 31 { "in_progress" } else { "completed" },
        })).collect::<Vec<_>>()})
        .to_string();
        let render = |content: &str, width, budget| {
            project_pinned_todo_card(
                content,
                width,
                crate::config::DiffDisplayMode::Off,
                budget,
                |rows| {
                    assert_eq!(rows.len(), 33);
                    assert!(rows.iter().all(|row| row.width() <= width as usize));
                    rows[1].to_string()
                },
            )
        };
        for _ in 0..2 {
            assert!(render(&plan, 100, Some(4)).contains("lane31"));
        }
        let edited = plan.replace("lane31", "new-31");
        assert!(render(&edited, 100, Some(4)).contains("new-31"));
        assert!(render(&edited, 100, None).contains("lane0"));
        render(&edited, 16, Some(4));
        assert!(render(&plan, 100, Some(4)).contains("lane31"));
    }

    #[test]
    fn pinned_todo_cache_does_not_prioritize_when_many_items_share_a_lane() {
        let plan = serde_json::json!({"todos": (0..32).map(|i| serde_json::json!({
            "id": format!("task-{i}"), "content": format!("Task {i}"),
            "stage": 1, "group": if i == 31 { "active" } else { "finished" },
            "status": if i == 31 { "in_progress" } else { "completed" }, "priority": "high"
        })).collect::<Vec<_>>()})
        .to_string();
        project_pinned_todo_card(
            &plan,
            90,
            crate::config::DiffDisplayMode::Off,
            Some(3),
            |rows| {
                assert_eq!(rows.len(), 3);
                assert!(rows[1].to_string().contains("finished"));
                assert!(rows[2].to_string().contains("active"));
            },
        );
    }
}
