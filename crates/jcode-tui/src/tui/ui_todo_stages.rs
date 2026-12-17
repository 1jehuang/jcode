//! Stage rows and swarm agent chips for todo cards.
//!
//! Layout comes from [`crate::todo::stages::stage_layout`], the same function
//! `run_plan` uses, so the card always matches execution order. The header row
//! labels each phase with its pips (`phase 1 ●●●  phase 2 ○○`). Below it each
//! lane (todo group) is one row: its worker's todo-status strip, its name,
//! then its coordinator todo titles left to right. If worker todos are not
//! available, the strip falls back to the coordinator items. Lanes run in
//! parallel within a phase, titles along a row in
//! sequence. No divider lines or rails. A list with no stages renders exactly
//! like a plain checklist.
//!
//! Agents are swarm workers linked through `TodoItem::assigned_to`. They are
//! shown as their session emoji (🦊, 🐑, ...) with a short live activity note.

use super::*;
#[path = "ui_todo_stages_stage_lines.rs"]
mod stage_lines;
#[cfg(test)]
pub(crate) use stage_lines::push_stage_lines;
pub(crate) use stage_lines::{StageLayout, push_ordered_stage_lines};

pub(super) fn work_rank(items: &[&crate::todo::TodoItem], agents: &[TodoCardAgent]) -> u8 {
    let statuses = lane_item_statuses(items, agents);
    if statuses
        .iter()
        .any(|(s, live)| *live && *s == "in_progress")
        || lane_live_agent(items, agents).is_some()
    {
        0
    } else if statuses
        .iter()
        .any(|(s, _)| matches!(*s, "in_progress" | "self_in_progress"))
    {
        1
    } else {
        2
    }
}

use unicode_width::UnicodeWidthStr;

/// Display-only snapshot of a swarm worker attached to the todo card payload.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct TodoCardAgent {
    pub session_id: String,
    #[serde(skip)]
    pub(crate) gateway_icon: Option<char>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_status: Option<crate::protocol::SwarmLiveStatus>,
    /// Global swarm navigation digit, assigned by session id in display order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortcut: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub status: String,
    /// Short live activity note (current tool intent or status detail).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub age_secs: Option<u64>,
    /// Seconds since the worker's last tool event or token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_age_secs: Option<u64>,
    /// Explicit scoped wait metadata, independent of todo intent history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_age_secs: Option<u64>,
    /// Ordered statuses of the worker's own todos, not the coordinator's lane tasks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub todo_statuses: Vec<String>,
}

impl TodoCardAgent {
    pub(crate) fn from_member(member: &crate::protocol::SwarmMemberStatus) -> Self {
        let task_activity = member
            .todo_items
            .iter()
            .find(|item| item.status == "in_progress")
            .and_then(|item| {
                item.tool_intents
                    .iter()
                    .rev()
                    .find(|intent| intent.status == "running")
                    .or_else(|| item.tool_intents.last())
                    .map(|intent| {
                        let intent_text = intent.intent.trim();
                        if intent_text.is_empty() {
                            intent.tool_name.clone()
                        } else {
                            intent_text.to_string()
                        }
                    })
                    .or_else(|| Some(item.content.clone()))
            });
        let activity = if !is_live_status(&member.status) {
            member
                .detail
                .clone()
                .filter(|detail| !detail.trim().is_empty())
                .or_else(|| {
                    member
                        .runtime
                        .live_status
                        .as_ref()
                        .and_then(|live| live.stop_reason.clone())
                })
        } else {
            task_activity.or_else(|| member.detail.clone())
        }
        .map(|text| text.lines().next().unwrap_or_default().trim().to_string())
        .filter(|text| !text.is_empty());
        Self {
            session_id: member.session_id.clone(),
            gateway_icon: None,
            live_status: member.runtime.live_status.clone(),
            shortcut: None,
            name: member.friendly_name.clone(),
            status: if member.runtime.wait_reason.is_some() && is_live_status(&member.status) {
                "waiting".to_string()
            } else {
                member.status.clone()
            },
            wait_reason: member.runtime.wait_reason.clone(),
            wait_age_secs: member.runtime.wait_age_secs,
            activity,
            age_secs: member.status_age_secs,
            activity_age_secs: member.runtime.activity_age_secs,
            todo_statuses: if member.runtime.todo_statuses.is_empty() {
                member
                    .todo_items
                    .iter()
                    .filter(|item| !crate::todo::todo_status_is_cancelled(&item.status))
                    .map(|item| item.status.clone())
                    .collect()
            } else {
                member
                    .runtime
                    .todo_statuses
                    .iter()
                    .filter(|status| !crate::todo::todo_status_is_cancelled(status))
                    .cloned()
                    .collect()
            },
        }
    }

    fn matches(&self, key: &str) -> bool {
        let key = key.trim();
        !key.is_empty()
            && (self.session_id == key
                || self.name.as_deref() == Some(key)
                || crate::id::extract_session_name(&self.session_id) == Some(key))
    }

    fn icon(&self) -> String {
        if let Some(icon) = self.gateway_icon {
            return icon.to_string();
        }
        let name = self
            .name
            .as_deref()
            .or_else(|| crate::id::extract_session_name(&self.session_id));
        match name.map(crate::id::session_icon) {
            Some(icon) if icon != "💫" => icon.to_string(),
            _ => name
                .and_then(|name| name.chars().next())
                .map(|c| c.to_string())
                .unwrap_or_else(|| "◆".to_string()),
        }
    }
}

/// Gateway UUIDs have no animal name. Allocate in plan order (before activity
/// sorting), so a worker keeps its icon when live member data disappears.
pub(super) fn assign_gateway_icons(
    todos: &[crate::todo::TodoItem],
    agents: &mut Vec<TodoCardAgent>,
) {
    const ICONS: &str = "🦊🐼🦉🐙🐢🦋🐬🐝🐧🐸🦁🐳🐞🐰🐯🐨🦄🦀🐌🐶🐱🐘🦒🐮🐥🐟🐲🐍🦇🐺🐴🦔";
    let mut icons = ICONS.chars().cycle();
    let mut seen = std::collections::HashSet::new();
    for id in todos.iter().filter_map(|todo| todo.assigned_to.as_deref()) {
        if !id.starts_with("gateway-swarm:::") || !seen.insert(id) {
            continue;
        }
        let icon = icons.next();
        if let Some(agent) = agents.iter_mut().find(|agent| agent.session_id == id) {
            if !agent
                .name
                .as_deref()
                .is_some_and(|name| crate::id::session_icon(name) != "💫")
            {
                agent.gateway_icon = icon;
            }
        } else {
            // A display-only owner, not evidence of running work.
            agents.push(TodoCardAgent {
                session_id: id.into(),
                gateway_icon: icon,
                ..Default::default()
            });
        }
    }
}

/// Emoji for an `assigned_to` value with no live member record.
fn fallback_icon(assigned_to: &str) -> String {
    let name = crate::id::extract_session_name(assigned_to).unwrap_or(assigned_to);
    let icon = crate::id::session_icon(name);
    if icon == "💫" {
        name.chars()
            .next()
            .map(|c| c.to_string())
            .unwrap_or_default()
    } else {
        icon.to_string()
    }
}

/// Header roster of swarm agents, split into who is still on the job and who
/// has finished: `🦊🐑  · ✓ 🦀🐢`. Working agents (running, queued, blocked,
/// failed) come first with their state marks; agents whose work is done are
/// grouped after a dim `· ✓`. An agent counts as done when every todo it owns
/// is finished, or its status is terminal-success.
pub(crate) fn agent_roster_spans(
    todos: &[&crate::todo::TodoItem],
    agents: &[TodoCardAgent],
) -> Vec<Span<'static>> {
    if crate::todo::stages::has_stages(todos.iter().copied()) {
        // The lane headings already identify all owners.
        return Vec::new();
    }
    let mut order: Vec<(String, String)> = Vec::new();
    for todo in todos {
        let Some(assigned) = todo.assigned_to.as_deref() else {
            continue;
        };
        if assigned == "@self" {
            continue;
        }
        // Lane headings carry ownership. Plain lists retain only owners not
        // already represented by an active task row.
        if todos.iter().any(|item| {
            (item.status == "in_progress"
                || item
                    .group
                    .as_deref()
                    .is_some_and(|group| !group.trim().is_empty()))
                && item.assigned_to.as_deref().is_some_and(|owner| {
                    owner == assigned
                        || agents
                            .iter()
                            .any(|agent| agent.matches(assigned) && agent.matches(owner))
                })
        }) {
            continue;
        }
        let agent = agents.iter().find(|agent| agent.matches(assigned));
        let key = agent
            .map(|agent| agent.session_id.clone())
            .unwrap_or_else(|| assigned.to_string());
        if !order.iter().any(|(existing, _)| *existing == key) {
            order.push((key, assigned.to_string()));
        }
    }
    let mut working = Vec::new();
    let mut done = Vec::new();
    for (_, assigned) in &order {
        let agent = agents.iter().find(|agent| agent.matches(assigned));
        let icon = agent
            .map(TodoCardAgent::icon)
            .unwrap_or_else(|| fallback_icon(assigned));
        let owns_open_work = todos.iter().any(|todo| {
            !is_done(todo)
                && todo.assigned_to.as_deref().is_some_and(|owner| {
                    owner == assigned || agent.is_some_and(|agent| agent.matches(owner))
                })
        });
        let status = agent.map(|agent| agent.status.as_str()).unwrap_or("");
        let finished = (!assigned.starts_with("gateway-swarm:::")
            && matches!(status, "completed" | "done" | "stopped"))
            || (!owns_open_work && !matches!(status, "failed" | "crashed"));
        if finished {
            done.push(Span::raw(icon));
        } else {
            working.push(Span::raw(icon));
            if let Some((mark, color)) = agent_state_mark(status) {
                working.push(Span::styled(mark, Style::default().fg(color)));
            }
        }
    }
    let mut spans = Vec::new();
    if working.is_empty() && done.is_empty() {
        return spans;
    }
    spans.push(Span::raw("  "));
    spans.extend(working.iter().cloned());
    if !done.is_empty() {
        let dim = Style::default().fg(later_phase_color());
        spans.push(Span::styled(
            if working.is_empty() {
                "✓ "
            } else {
                "  · ✓ "
            },
            dim,
        ));
        spans.extend(done);
    }
    spans
}

fn agent_state_mark(status: &str) -> Option<(&'static str, Color)> {
    match status {
        "waiting" => Some(("◷", rgb(225, 165, 90))),
        "failed" | "crashed" => Some(("✗", todo_failure_color())),
        "blocked" | "waiting_network" | "running_stale" => Some(("⏸", rgb(225, 165, 90))),
        "stopped" => Some(("◼", todo_meta_color())),
        _ => None,
    }
}

fn stage_color() -> Color {
    rgb(150, 130, 210)
}

fn is_done(todo: &crate::todo::TodoItem) -> bool {
    matches!(todo.status.as_str(), "completed" | "cancelled")
}

fn width_of(spans: &[Span<'static>]) -> usize {
    spans.iter().map(|span| span.content.width()).sum()
}

/// Lay out todos with stage lanes ordered consistently: a group keeps the same
/// relative column order in every stage it appears in.
pub(super) fn ordered_layout(
    todos: &[&crate::todo::TodoItem],
) -> Vec<crate::todo::stages::TodoStage> {
    if !crate::todo::stages::has_stages(todos.iter().copied()) {
        return Vec::new();
    }
    let mut stages = crate::todo::stages::stage_layout(todos);
    let mut order = std::collections::HashMap::new();
    for stage in &mut stages {
        for lane in &stage.lanes {
            if let Some(group) = &lane.group {
                let next = order.len();
                order.entry(group.clone()).or_insert(next);
            }
        }
        stage.lanes.sort_by_cached_key(|lane| {
            lane.group
                .as_ref()
                .and_then(|group| order.get(group).copied())
                .unwrap_or(usize::MAX)
        });
    }
    stages
}

/// Index of the first stage that still has open work.
fn current_stage(
    stages: &[crate::todo::stages::TodoStage],
    todos: &[&crate::todo::TodoItem],
) -> Option<usize> {
    stages
        .iter()
        .position(|stage| stage.item_indices().any(|i| !is_done(todos[i])))
}

fn todo_pip_status(todo: &crate::todo::TodoItem) -> &str {
    if crate::todo::todo_requires_user_auth(todo) {
        "requires_user_auth"
    } else if crate::todo::is_incomplete_todo(todo) && !todo.blocked_by.is_empty() {
        "blocked"
    } else if todo.status == "in_progress" && todo.assigned_to.as_deref() == Some("@self") {
        "self_in_progress"
    } else {
        &todo.status
    }
}

fn pip_span(todo: &crate::todo::TodoItem) -> Span<'static> {
    status_pip_span(todo_pip_status(todo))
}

fn status_pip_span(status: &str) -> Span<'static> {
    let (glyph, color) = match status {
        "requires_user_auth" => ("✋", rgb(225, 165, 90)),
        "blocked" => ("⊘", rgb(225, 165, 90)),
        "completed" => ("●", rgb(100, 180, 100)),
        "in_progress" => ("●", asap_color()),
        "self_in_progress" => ("●", rgb(255, 200, 100)),
        _ => ("○", rgb(90, 90, 105)),
    };
    Span::styled(glyph, Style::default().fg(color))
}

/// Placeholder written into cached card lines for a dot whose worker is live.
/// [`animate_lane_spinners`] swaps it for the current spinner frame on every
/// draw, so the line cache stays valid while the dot still moves. A narrow
/// one-cell glyph that is also a sensible static fallback (`◍`).
pub(crate) const LIVE_DOT_SENTINEL: &str = "\u{25CD}";

/// Worker states that mean the agent is actively running right now.
fn is_live_status(status: &str) -> bool {
    jcode_tui_render::swarm_gallery::is_active_status(status)
}

/// No tool event or token for this long reads as "quiet" (amber).
const QUIET_AFTER_SECS: u64 = 120;

/// Replace live-dot placeholders with the wall-clock spinner frame. Cheap:
/// only lines that contain the placeholder are touched.
pub(crate) fn animate_lane_spinners(lines: &mut [Line<'static>]) {
    let elapsed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| (d.as_millis() % 10_000) as f32 / 1000.0)
        .unwrap_or(0.0);
    let glyph = super::super::activity_indicator(elapsed, 12.5);
    for line in lines {
        for span in &mut line.spans {
            if span.content.contains(LIVE_DOT_SENTINEL) {
                span.content = span.content.replace(LIVE_DOT_SENTINEL, glyph).into();
            }
        }
    }
}

/// Header pips labelled per phase: `phase 1 ●●●  phase 2 ●○  phase 3 ○○`.
///
/// Narrower widths fall back to `1 ●●●  2 ●○`, then proportionally compressed
/// per-phase pips that preserve each phase's status ratio, and finally plain
/// proportional pips if even one pip per phase cannot fit. A list without
/// stages produces the same pips as before.
pub(crate) fn push_stage_pips(
    spans: &mut Vec<Span<'static>>,
    todos: &[&crate::todo::TodoItem],
    max_width: usize,
) {
    push_layout_pips(spans, todos, &ordered_layout(todos), max_width);
}

pub(super) fn push_layout_pips(
    spans: &mut Vec<Span<'static>>,
    todos: &[&crate::todo::TodoItem],
    stages: &[crate::todo::stages::TodoStage],
    max_width: usize,
) {
    if stages.is_empty() {
        push_todo_status_pips(spans, todos.iter().copied(), max_width);
        return;
    }
    let current = current_stage(stages, todos);
    let label_style = |index: usize| phase_style(index, current);
    let exact_variant = |prefix: &str| -> Vec<Span<'static>> {
        let mut out = Vec::new();
        for (index, stage) in stages.iter().enumerate() {
            if index > 0 {
                out.push(Span::raw("  "));
            }
            let label = match stage.number {
                Some(n) => format!("{prefix}{n} "),
                None => String::new(),
            };
            if !label.is_empty() {
                out.push(Span::styled(label, label_style(index)));
            }
            out.extend(stage.item_indices().map(|i| pip_span(todos[i])));
        }
        out
    };
    // Each pip takes at least one cell. Huge plans always use compression.
    if todos.len() <= max_width {
        for prefix in ["phase ", ""] {
            let candidate = exact_variant(prefix);
            if width_of(&candidate) <= max_width {
                spans.extend(candidate);
                return;
            }
        }
    }

    // Proportionally compress pips per stage so each stage keeps its status
    // ratio in dots instead of collapsing to done/total numbers.
    let labels: Vec<String> = stages
        .iter()
        .map(|stage| match stage.number {
            Some(n) => format!("{n} "),
            None => String::new(),
        })
        .collect();
    let fixed_width: usize =
        labels.iter().map(|l| l.width()).sum::<usize>() + stages.len().saturating_sub(1) * 2;
    let pip_budget = max_width.saturating_sub(fixed_width);
    let non_empty = stages.iter().filter(|s| !s.is_empty()).count();
    if non_empty > 0 && pip_budget >= non_empty {
        let total_items: usize = stages.iter().map(|s| s.len()).sum();
        let target = pip_budget.min(total_items);
        let mut alloc: Vec<usize> = stages
            .iter()
            .map(|stage| {
                if stage.is_empty() {
                    0
                } else {
                    (((stage.len() as f64 / total_items as f64) * target as f64).round() as usize)
                        .clamp(1, stage.len())
                }
            })
            .collect();
        let mut sum: usize = alloc.iter().sum();
        while sum > target {
            if let Some((idx, _)) = alloc
                .iter()
                .enumerate()
                .filter(|(_, a)| **a > 1)
                .max_by_key(|(_, a)| **a)
            {
                alloc[idx] -= 1;
                sum -= 1;
            } else {
                break;
            }
        }
        while sum < target {
            if let Some((idx, _)) = stages
                .iter()
                .enumerate()
                .filter(|(i, s)| alloc[*i] < s.len())
                .max_by_key(|(i, s)| s.len() - alloc[*i])
            {
                alloc[idx] += 1;
                sum += 1;
            } else {
                break;
            }
        }
        let mut out = Vec::new();
        for (index, stage) in stages.iter().enumerate() {
            if index > 0 {
                out.push(Span::raw("  "));
            }
            if !labels[index].is_empty() {
                out.push(Span::styled(labels[index].clone(), label_style(index)));
            }
            push_todo_status_pips(
                &mut out,
                stage.item_indices().map(|i| todos[i]),
                alloc[index],
            );
        }
        if width_of(&out) <= max_width {
            spans.extend(out);
            return;
        }
    }

    push_todo_status_pips(spans, todos.iter().copied(), max_width);
}

/// Agent emoji (with failure marks) and the live activity of the lane's
/// running worker.
fn lane_agent_chip(
    lane_todos: &[&crate::todo::TodoItem],
    agents: &[TodoCardAgent],
) -> (Vec<Span<'static>>, String) {
    let mut spans = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut note = String::new();
    for todo in lane_todos {
        let Some(assigned) = todo
            .assigned_to
            .as_deref()
            .filter(|value| !value.trim().is_empty())
        else {
            continue;
        };
        if assigned == "@self" {
            if todo_pip_status(todo) == "self_in_progress" && !seen.iter().any(|key| key == "@self")
            {
                seen.push("@self".to_string());
                spans.push(Span::styled("you", Style::default().fg(rgb(255, 200, 100))));
            }
            continue;
        }
        let agent = agents.iter().find(|agent| agent.matches(assigned));
        let key = agent
            .map(|agent| agent.session_id.clone())
            .unwrap_or_else(|| assigned.to_string());
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        spans.push(Span::raw(
            agent
                .map(TodoCardAgent::icon)
                .unwrap_or_else(|| fallback_icon(assigned)),
        ));
        if let Some(agent) = agent {
            if let Some((mark, color)) = agent_state_mark(&agent.status) {
                spans.push(Span::styled(mark, Style::default().fg(color)));
            }
            if note.is_empty() && todo.status == "in_progress" {
                note = agent_note(agent, lane_todos);
            }
        }
    }
    (spans, note)
}

fn activity_matches_title(activity: &str, todos: &[&crate::todo::TodoItem]) -> bool {
    let normalized = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let activity = normalized(activity);
    todos
        .iter()
        .any(|todo| activity == normalized(&todo.content))
}

fn agent_note(agent: &TodoCardAgent, todos: &[&crate::todo::TodoItem]) -> String {
    let waiting = agent.status == "waiting";
    let mut note = if waiting {
        agent
            .wait_reason
            .clone()
            .unwrap_or_else(|| "waiting".into())
    } else {
        agent
            .activity
            .clone()
            .filter(|activity| !activity_matches_title(activity, todos))
            .unwrap_or_default()
    };
    let age = if waiting {
        agent.wait_age_secs
    } else {
        agent.age_secs
    };
    if let Some(age) = age.filter(|age| *age >= 2) {
        if !note.is_empty() {
            note.push_str(" · ");
        }
        note.push_str(&jcode_tui_render::swarm_gallery::humanize_age(age));
    }
    note
}

/// Style for everything that belongs to one phase: its header label and the
/// names of its lanes share it, so a lane visibly belongs to its phase. The
/// active phase is bold, finished phases normal, later phases dimmed.
fn phase_style(index: usize, current: Option<usize>) -> Style {
    match current {
        Some(current) if index == current => Style::default().fg(stage_color()).bold(),
        Some(current) if index > current => Style::default().fg(later_phase_color()),
        _ => Style::default().fg(stage_color()),
    }
}

fn later_phase_color() -> Color {
    rgb(105, 100, 135)
}

/// Group name (styled like its phase label) followed by the worker emoji.
fn lane_name_spans(
    group: Option<&str>,
    style: Style,
    lane_todos: &[&crate::todo::TodoItem],
    agents: &[TodoCardAgent],
) -> Vec<Span<'static>> {
    let mut name = Vec::new();
    if let Some(group) = group {
        name.push(Span::styled(group.to_string(), style));
    }
    let (chip, _) = lane_agent_chip(lane_todos, agents);
    if !chip.is_empty() {
        if !name.is_empty() {
            name.push(Span::raw(" "));
        }
        name.extend(chip);
        // During startup the worker can be running before it picks a task.
        // Animate the owner, leaving all pending task dots untouched.
        if !lane_todos
            .iter()
            .any(|todo| todo_pip_status(todo) == "in_progress")
            && lane_live_agent(lane_todos, agents).is_some_and(|agent| agent.live_status.is_none())
        {
            name.push(Span::styled(LIVE_DOT_SENTINEL, style));
        }
    }
    name
}

fn lane_item_statuses<'a>(
    lane_todos: &[&'a crate::todo::TodoItem],
    agents: &'a [TodoCardAgent],
) -> Vec<(&'a str, bool)> {
    let mut seen = std::collections::HashSet::new();
    let mut statuses = Vec::new();
    for todo in lane_todos {
        if matches!(todo_pip_status(todo), "blocked" | "requires_user_auth") {
            statuses.push((todo_pip_status(todo), false));
            continue;
        }
        let agent = todo
            .assigned_to
            .as_deref()
            .and_then(|key| agents.iter().find(|agent| agent.matches(key)))
            .filter(|agent| !agent.todo_statuses.is_empty());
        if let Some(agent) = agent {
            // Several coordinator todos may point at the same worker.
            if seen.insert(agent.session_id.as_str()) {
                statuses.extend(
                    agent
                        .todo_statuses
                        .iter()
                        .map(|status| (status.as_str(), is_live_status(&agent.status))),
                );
            }
        } else {
            statuses.push((
                todo_pip_status(todo),
                lane_live_agent(&[todo], agents).is_some(),
            ));
        }
    }
    statuses
}

/// One dot per worker todo, falling back to coordinator todos without a worker list.
fn lane_strip_spans(statuses: &[(&str, bool)], strip_width: usize) -> Vec<Span<'static>> {
    let strip: Vec<Span<'static>> = statuses
        .iter()
        .map(|(status, live)| {
            let mut span = status_pip_span(status);
            if *live && *status == "in_progress" {
                span.content = LIVE_DOT_SENTINEL.into();
            }
            span
        })
        .collect();
    let mut strip =
        super::truncate_line_with_ellipsis_to_width(&Line::from(strip), strip_width).spans;
    strip.push(Span::raw(
        " ".repeat(strip_width.saturating_sub(width_of(&strip)) + 2),
    ));
    strip
}

/// The lane's live worker, if any (first assigned agent that is running).
fn lane_live_agent<'a>(
    lane_todos: &[&crate::todo::TodoItem],
    agents: &'a [TodoCardAgent],
) -> Option<&'a TodoCardAgent> {
    lane_todos
        .iter()
        .filter(|todo| {
            todo_pip_status(todo) == "in_progress"
                || (todo_pip_status(todo) == "pending"
                    && todo
                        .assigned_to
                        .as_deref()
                        .is_some_and(|id| id.starts_with("gateway-swarm:::")))
        })
        .filter_map(|todo| todo.assigned_to.as_deref())
        .filter_map(|assigned| agents.iter().find(|agent| agent.matches(assigned)))
        .find(|agent| is_live_status(&agent.status))
}

/// Lane-end note: the worker's current intent and how long since it last did
/// anything, e.g. `running justrust test · 12s`. Past [`QUIET_AFTER_SECS`]
/// the age reads `quiet 3m` in amber. Failed / blocked workers say so.
fn lane_note_spans(
    lane_todos: &[&crate::todo::TodoItem],
    agents: &[TodoCardAgent],
) -> Vec<Span<'static>> {
    if lane_todos
        .iter()
        .any(|todo| crate::todo::todo_requires_user_auth(todo))
    {
        return vec![Span::styled(
            "Needs your login",
            Style::default().fg(rgb(225, 165, 90)),
        )];
    }
    let meta = Style::default().fg(todo_meta_color());
    let assigned: Vec<&TodoCardAgent> = lane_todos
        .iter()
        .filter(|todo| !is_done(todo))
        .filter_map(|todo| todo.assigned_to.as_deref())
        .filter_map(|assigned| agents.iter().find(|agent| agent.matches(assigned)))
        .collect();
    if assigned.iter().any(|agent| agent.live_status.is_some()) {
        return Vec::new(); // The shared processing line below owns live status.
    }
    if let Some(agent) = assigned
        .iter()
        .find(|agent| matches!(agent.status.as_str(), "failed" | "crashed"))
    {
        let reason = agent
            .activity
            .clone()
            .filter(|activity| !activity_matches_title(activity, lane_todos))
            .unwrap_or_else(|| "failed".into());
        return vec![
            Span::styled(
                format!("✗ {reason}"),
                Style::default().fg(todo_failure_color()),
            ),
            Span::styled(" · swarm retry", Style::default().fg(todo_meta_color())),
        ];
    }
    if let Some(agent) = assigned
        .iter()
        .find(|agent| matches!(agent.status.as_str(), "blocked" | "waiting_network"))
    {
        let reason = agent
            .activity
            .clone()
            .filter(|activity| !activity_matches_title(activity, lane_todos))
            .unwrap_or_else(|| "needs input".into());
        return vec![Span::styled(
            format!("⏸ {reason}"),
            Style::default().fg(rgb(225, 165, 90)),
        )];
    }
    if let Some(agent) = assigned.iter().find(|agent| agent.status == "waiting") {
        let reason = agent.wait_reason.as_deref().unwrap_or("waiting");
        let mut note = reason
            .lines()
            .next()
            .unwrap_or("waiting")
            .trim()
            .to_string();
        if let Some(age) = agent.wait_age_secs.filter(|age| *age >= 2) {
            note.push_str(&format!(
                " · {}",
                jcode_tui_render::swarm_gallery::humanize_age(age)
            ));
        }
        return vec![Span::styled(note, Style::default().fg(rgb(225, 165, 90)))];
    }
    let Some(agent) = lane_live_agent(lane_todos, agents) else {
        // Gateway exit can precede the coordinator closing its own task.
        return assigned
            .iter()
            .filter(|agent| {
                agent.session_id.starts_with("gateway-swarm:::")
                    && matches!(agent.status.as_str(), "completed" | "stopped")
            })
            .find_map(|agent| agent.activity.clone())
            .map_or_else(Vec::new, |note| vec![Span::styled(note, meta)]);
    };
    let mut spans = Vec::new();
    if let Some(activity) = agent
        .activity
        .as_deref()
        .filter(|a| !a.trim().is_empty() && !activity_matches_title(a, lane_todos))
    {
        spans.push(Span::styled(activity.to_string(), meta));
    }
    let age = agent.activity_age_secs.or(agent.age_secs);
    if let Some(age) = age {
        let sep = if spans.is_empty() { "" } else { " · " };
        if age >= QUIET_AFTER_SECS {
            spans.push(Span::styled(sep, meta));
            spans.push(Span::styled(
                format!(
                    "quiet {}",
                    jcode_tui_render::swarm_gallery::humanize_age(age)
                ),
                Style::default().fg(rgb(225, 165, 90)),
            ));
        } else if age >= 2 {
            spans.push(Span::styled(
                format!(
                    "{sep}{}",
                    jcode_tui_render::swarm_gallery::humanize_age(age)
                ),
                meta,
            ));
        }
    }
    spans
}

/// Non-phased lanes show ownership once at the heading, never on each task.
pub(crate) fn render_group_header(
    label: &str,
    todos: &[&crate::todo::TodoItem],
    agents: &[TodoCardAgent],
    base_indent: &str,
    inner_width: usize,
) -> Line<'static> {
    let mut spans = vec![Span::styled(
        label.to_string(),
        Style::default().fg(todo_group_color()).bold(),
    )];
    let has_group = todos.iter().any(|todo| {
        todo.group
            .as_deref()
            .is_some_and(|group| !group.trim().is_empty())
    });
    if has_group {
        let (chip, _) = lane_agent_chip(todos, agents);
        if !chip.is_empty() {
            spans.push(Span::raw(" "));
            spans.extend(chip);
        }
    }
    spans.push(Span::raw("  "));
    let room = inner_width.saturating_sub(width_of(&spans));
    push_stage_pips(&mut spans, todos, room);
    if has_group {
        let note = lane_note_spans(todos, agents);
        if !note.is_empty() {
            spans.push(Span::raw("  "));
            spans.extend(note);
        }
    }
    todo_card_line(spans, base_indent, inner_width)
}

/// Titles never shrink below this many cells before earlier finished titles
/// are dropped to make room.
const MIN_TITLE_CELLS: usize = 8;

/// A lane's titles in order (`a, b, c`), coloured by status, each capped to a
/// fair share of the row so every task stays visible.
fn lane_titles_spans(lane_todos: &[&crate::todo::TodoItem], width: usize) -> Vec<Span<'static>> {
    let comma = || Span::styled(", ", Style::default().fg(rgb(105, 100, 135)));
    let title = |todo: &crate::todo::TodoItem| -> Span<'static> {
        // Index 2 is the title. Trailing spans (blocker suffix) are shown in
        // the blocked footer; budgets below are sized from the title width.
        todo_card_item_spans(todo, false)
            .into_iter()
            .nth(2)
            .unwrap_or_else(|| Span::raw(todo.content.clone()))
    };
    // Every shown title gets a fair share of the row, so a long first title
    // cannot push the rest off screen. Short titles give their spare cells to
    // longer ones. Leading finished titles drop first when even the minimum
    // share does not fit (the dot strip still counts them).
    let fit = |items: &[&crate::todo::TodoItem]| -> Option<Vec<Span<'static>>> {
        let n = items.len();
        let budget = width.checked_sub(2 * n.saturating_sub(1))?;
        let natural: Vec<usize> = items.iter().map(|t| t.content.width()).collect();
        let mut caps = natural.clone();
        if natural.iter().sum::<usize>() > budget {
            let mut sorted = natural.clone();
            sorted.sort_unstable();
            let mut remaining = budget;
            let mut cap = 0;
            for (i, w) in sorted.iter().enumerate() {
                let share = remaining / (n - i);
                if *w <= share {
                    remaining -= w;
                } else {
                    cap = share;
                    break;
                }
            }
            if cap < MIN_TITLE_CELLS.min(*natural.iter().max().unwrap_or(&0)) {
                return None;
            }
            caps = natural.iter().map(|w| (*w).min(cap)).collect();
        }
        let mut spans = Vec::new();
        for (i, (todo, cap)) in items.iter().zip(caps).enumerate() {
            if i > 0 {
                spans.push(comma());
            }
            let mut span = title(todo);
            if span.content.width() > cap {
                span.content = format!(
                    "{}…",
                    truncate_to_width(&span.content, cap.saturating_sub(1))
                )
                .into();
            }
            spans.push(span);
        }
        Some(spans)
    };
    let done_prefix = lane_todos.iter().take_while(|todo| is_done(todo)).count();
    let max_skip = done_prefix.min(lane_todos.len().saturating_sub(1));
    for skip in 0..=max_skip {
        if let Some(spans) = fit(&lane_todos[skip..]) {
            return spans;
        }
    }
    // Still too narrow: show the active-most tail and cut it.
    let spans = fit(&lane_todos[max_skip..max_skip + 1])
        .unwrap_or_else(|| vec![title(lane_todos[max_skip])]);
    super::truncate_line_with_ellipsis_to_width(&Line::from(spans), width).spans
}

/// Count satisfied explicit lane prerequisites. Missing IDs remain unsatisfied.
fn lane_prerequisite_progress(
    items: &[&crate::todo::TodoItem],
    todos: &[&crate::todo::TodoItem],
) -> Option<(usize, usize)> {
    let mut ids = std::collections::HashSet::new();
    let mut explicit = false;
    for item in items {
        if let Some(after) = &item.lane_after {
            explicit = true;
            ids.extend(after.iter().map(String::as_str));
        }
    }
    explicit.then(|| {
        let complete = ids
            .iter()
            .filter(|id| {
                todos
                    .iter()
                    .any(|todo| todo.id == **id && todo.status == "completed")
            })
            .count();
        (complete, ids.len())
    })
}

/// Keep telemetry on its own bounded logical row instead of squeezing it into
/// the task title or duplicating a passive worker gallery beside the todo band.
pub(super) fn push_lane_status_lines(
    lines: &mut Vec<Line<'static>>,
    todos: &[&crate::todo::TodoItem],
    agents: &[TodoCardAgent],
    indent: &str,
    width: usize,
) {
    push_lane_status_lines_inner(lines, todos, agents, indent, width, false);
}

/// Like [`push_lane_status_lines`], for callers that already render each todo
/// row: a waiting worker's reason is folded onto its row by
/// [`todo_wait_note`], so it does not get a second line here.
pub(super) fn push_lane_status_lines_below_rows(
    lines: &mut Vec<Line<'static>>,
    todos: &[&crate::todo::TodoItem],
    agents: &[TodoCardAgent],
    indent: &str,
    width: usize,
) {
    push_lane_status_lines_inner(lines, todos, agents, indent, width, true);
}

/// `Waiting for <task> · 18m` for a live worker blocked on this todo.
pub(crate) fn todo_wait_note(
    todo: &crate::todo::TodoItem,
    agents: &[TodoCardAgent],
) -> Option<String> {
    if crate::todo::todo_requires_user_auth(todo) || is_done(todo) {
        return None;
    }
    let agent = todo
        .assigned_to
        .as_deref()
        .and_then(|owner| agents.iter().find(|agent| agent.matches(owner)))?;
    if !is_live_status(&agent.status) && agent.status != "waiting" {
        return None;
    }
    let reason = agent.wait_reason.as_deref()?.lines().next()?.trim();
    if reason.is_empty() {
        return None;
    }
    let mut note = reason.to_string();
    if let Some(age) = agent.wait_age_secs.filter(|age| *age >= 2) {
        note.push_str(" · ");
        note.push_str(&jcode_tui_render::swarm_gallery::humanize_age(age));
    }
    Some(note)
}

fn push_lane_status_lines_inner(
    lines: &mut Vec<Line<'static>>,
    todos: &[&crate::todo::TodoItem],
    agents: &[TodoCardAgent],
    indent: &str,
    width: usize,
    fold_waiting: bool,
) {
    let mut seen = std::collections::HashSet::new();
    for todo in todos {
        if crate::todo::todo_requires_user_auth(todo) || is_done(todo) {
            continue; // Pause this item, not independent workers sharing its lane.
        }
        let Some(agent) = todo
            .assigned_to
            .as_deref()
            .and_then(|owner| agents.iter().find(|agent| agent.matches(owner)))
        else {
            continue;
        };
        if agent.live_status.is_none() && (agent.status.is_empty() || todo.status != "in_progress")
        {
            continue;
        }
        if fold_waiting && todo_wait_note(todo, agents).is_some() {
            continue;
        }
        if !seen.insert(agent.session_id.as_str()) {
            continue;
        }
        let mut live =
            agent
                .live_status
                .clone()
                .unwrap_or_else(|| crate::protocol::SwarmLiveStatus {
                    phase: agent.status.clone(),
                    elapsed_ms: agent.age_secs.unwrap_or(0).saturating_mul(1000),
                    // Legacy activity is already displayed in the heading or task row.
                    tool_intent: None,
                    stop_reason: (!is_live_status(&agent.status))
                        .then(|| agent.activity.clone())
                        .flatten(),
                    ..Default::default()
                });
        if matches!(
            agent.status.as_str(),
            "completed" | "done" | "failed" | "crashed" | "stopped" | "cancelled"
        ) {
            live.phase = agent.status.clone();
            live.stop_reason = agent.activity.clone().or(live.stop_reason);
        } else if let Some(reason) = &agent.wait_reason {
            live.phase = "waiting".into();
            live.stop_reason = Some(reason.clone());
        } else if is_done(todo) && todos.iter().all(|todo| is_done(todo)) {
            live.phase = "completed".into();
            live.stop_reason = Some("lane completed".into());
        } else if !is_live_status(&agent.status) {
            live.phase = agent.status.clone();
            if live.stop_reason.is_none() {
                live.stop_reason = agent.activity.clone();
            }
        }
        // The lane heading already identifies the worker. Transport diagnostics
        // belong in its opened view, not repeated under every pinned lane.
        live.connection_type = None;
        if matches!(
            live.phase.as_str(),
            "running" | "running_tool" | "streaming" | "sending" | "thinking" | "connecting"
        ) {
            live.status_detail = None;
        }
        if live.tool_intent.as_deref().is_some_and(|intent| {
            todos
                .iter()
                .any(|todo| todo.content.trim() == intent.trim())
        }) {
            live.tool_intent = None;
        }
        let mut row = vec![Span::raw("  ")];
        row.extend(
            super::super::input_ui::live_processing_status_line(
                &live,
                agent.activity_age_secs.map(|age| age as f32),
                LIVE_DOT_SENTINEL,
            )
            .spans,
        );
        lines.push(todo_card_line(row, indent, width));
    }
}

/// Grey out a span for a phase that has not started yet, keeping emoji intact.
fn dim_span(span: Span<'static>) -> Span<'static> {
    let style = span.style.fg(later_phase_color()).not_bold();
    Span::styled(span.content, style)
}

#[path = "ui_todo_stages/item_rows.rs"]
mod item_rows;
pub(crate) use item_rows::render_todo_item_line;
use item_rows::truncate_to_width;

#[cfg(test)]
#[path = "ui_todo_stages_tests.rs"]
mod tests;

/// `⏸ phase 2 blocked` when the active phase has a lane whose worker failed:
/// later phases cannot start until it is retried or reassigned.
#[path = "ui_todo_stages_blocked.rs"]
mod blocked;
pub(super) use blocked::blocked_layout_spans;
#[cfg(test)]
use blocked::blocked_phase_spans;
