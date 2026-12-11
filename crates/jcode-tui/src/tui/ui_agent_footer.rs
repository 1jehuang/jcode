//! Live worker activity beneath the composer.
use super::*;

pub(super) const MAX_ROWS: usize = 6;

pub(super) fn for_chat(
    app: &dyn TuiState,
    area: Rect,
    fixed_height: u16,
    hidden: bool,
) -> Vec<Line<'static>> {
    let budget = if hidden {
        0
    } else {
        area.height
            .saturating_sub(fixed_height.saturating_add(3))
            .min(MAX_ROWS as u16) as usize
    };
    lines(app, area.width, budget)
}

pub(super) fn draw(
    frame: &mut Frame,
    app: &dyn TuiState,
    areas: &[Rect],
    agents: Vec<Line<'static>>,
) {
    if areas[0].height > 0 {
        frame.render_widget(Paragraph::new(agents), areas[0]);
    }
    input_ui::draw_overscroll_status(frame, app, areas[1]);
    if areas[2].height > 0 {
        animations::draw_idle_animation(frame, app, areas[2]);
    }
}

pub(super) fn lines(app: &dyn TuiState, width: u16, max_rows: usize) -> Vec<Line<'static>> {
    if width == 0 || max_rows == 0 {
        return Vec::new();
    }
    let spinner =
        (app.animation_elapsed() * jcode_tui_render::swarm_gallery::STRIP_SPINNER_FPS) as usize;
    let members = app.inline_swarm_members();
    let order = info_widget::swarm_gallery::members_display_order(&members);
    let mut gallery = info_widget::swarm_gallery::badged_gallery(&members);
    for (member, row) in members.iter().zip(&mut gallery) {
        if let Some(live) = &member.runtime.live_status
            && jcode_tui_render::swarm_gallery::is_active_status(&member.status)
            && member.runtime.wait_reason.is_none()
        {
            let mut activity = input_ui::live_processing_status_line(
                live,
                member.runtime.activity_age_secs.map(|age| age as f32),
                "",
            )
            .to_string()
            .trim()
            .to_owned();
            let name = live
                .tool_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let intent = live
                .tool_intent
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            // ToolDone clears this identity while parallel tools can still be running.
            if name.is_some() || intent.is_some() {
                let mut matching_tools = member
                    .todo_items
                    .iter()
                    .filter(|todo| todo.status == "in_progress")
                    .flat_map(|todo| &todo.tool_intents)
                    .filter(|tool| {
                        tool.status == "running"
                            && name.is_none_or(|name| tool.tool_name.trim() == name)
                            && intent.is_none_or(|intent| tool.intent.trim() == intent)
                    });
                if let Some(tool) = matching_tools.next()
                    && matching_tools.next().is_none()
                    && let Some(progress) = &tool.progress
                {
                    activity.push_str(&format!(" · {}/{}", progress.current, progress.total));
                }
            }
            row.task = Some(activity);
            row.todo_items.clear();
        }
    }
    let mut rows: Vec<_> = jcode_tui_render::swarm_gallery::render_swarm_strip_vertical(
        &gallery,
        0,
        false,
        &[],
        None,
        spinner,
        width as usize,
        members.len(),
        members.len(),
    )
    .into_iter()
    .zip(order)
    .map(|(row, id)| {
        let active = members.iter().any(|member| {
            member.session_id == id
                && jcode_tui_render::swarm_gallery::is_active_status(&member.status)
        });
        (active, row)
    })
    .collect();
    for task in app.background_task_rows().iter().filter(|task| {
        ["subagent:", "workflow:", "teammate:"]
            .iter()
            .any(|prefix| task.label.starts_with(prefix))
    }) {
        let status = match task.status {
            crate::tui::BackgroundTaskRowStatus::Running => "running",
            crate::tui::BackgroundTaskRowStatus::Completed => "completed",
            crate::tui::BackgroundTaskRowStatus::Failed => "failed",
        };
        let label = task
            .label
            .split_once(':')
            .map_or(task.label.as_str(), |(_, label)| label)
            .trim();
        let progress = task
            .percent
            .map_or_else(String::new, |percent| format!(" {percent}%"));
        rows.push((
            task.status == crate::tui::BackgroundTaskRowStatus::Running,
            Line::from(vec![
                Span::styled(
                    format!(
                        "  {} ",
                        jcode_tui_render::swarm_gallery::status_glyph(status, spinner)
                    ),
                    Style::default().fg(jcode_tui_render::swarm_gallery::status_accent(status)),
                ),
                Span::raw(label.to_owned()),
                Span::styled(
                    format!(" · {status}{progress}"),
                    Style::default().fg(dim_color()),
                ),
            ]),
        ));
    }
    rows.sort_by_key(|(active, _)| !active);
    if rows.len() > max_rows {
        if max_rows == 1 {
            rows.truncate(1);
        } else {
            let hidden = rows.len() - (max_rows - 1);
            rows.truncate(max_rows - 1);
            rows.push((
                false,
                Line::styled(
                    format!("… {hidden} more agents"),
                    Style::default().fg(dim_color()),
                ),
            ));
        }
    }
    rows.into_iter()
        .map(|(_, mut line)| {
            for span in &mut line.spans {
                span.content = span
                    .content
                    .chars()
                    .map(|c| if c.is_control() { ' ' } else { c })
                    .collect::<String>()
                    .into();
            }
            truncate_line_with_ellipsis_to_width(&line, width as usize)
        })
        .collect()
}
