//! Same card chrome and selection palette as the runtime and onboarding views.
use super::*;
use ecs::{CLUSTER, HARD_LIMIT, REGION};
use ratatui::style::Color;

const SIDE_BY_SIDE: u16 = 80;

fn label(phase: Phase) -> (&'static str, Color) {
    match phase {
        Phase::Warm => ("WARM", GOOD),
        Phase::Starting => ("STARTING", WARN),
        Phase::Stopping => ("STOPPING", WARN),
        Phase::Stopped => ("STOPPED", MUTED),
    }
}

fn value(v: Option<impl ToString>) -> String {
    v.map_or_else(|| "-".into(), |v| v.to_string())
}

fn elapsed(seconds: Option<u64>) -> String {
    value(seconds.map(fmt_uptime))
}

fn clock(timestamp: Option<u64>, short: bool) -> String {
    let format = if short {
        "%H:%M:%S"
    } else {
        "%Y-%m-%d %H:%M:%S"
    };
    value(
        timestamp
            .and_then(|t| chrono::DateTime::from_timestamp(t as i64, 0))
            .map(|t| t.format(format).to_string()),
    )
}

fn header(frame: &mut Frame, area: Rect, state: &Dashboard, refreshing: bool) {
    let block = card(vec![bold("Jcode Sandbox", HEADER)], false);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let w = inner.width as usize;
    let mut source = match (state.error, state.updated) {
        (Some(_), Some(_)) => pill("Stale", Tone::Bad),
        (Some(_), None) => pill("Offline", Tone::Bad),
        (None, None) => pill("Loading", Tone::Warn),
        _ if state.demo => pill("Demo", Tone::Warn),
        _ => pill("Online", Tone::Ok),
    };
    source.push(s(format!("  {CLUSTER} · {REGION}"), INK));
    if let Some(at) = state.updated
        && !state.demo
    {
        let age = now_unix_s().saturating_sub(at);
        source.push(s(format!("  ·  updated {} ago", fmt_uptime(age)), MUTED));
    }
    if refreshing {
        source.push(s("  ·  refreshing", WARN));
    }
    if w >= 90 || (state.demo && w >= 66) {
        source.push(s("  ·  ECS Fargate  ·  read-only", MUTED));
    } else if w >= 72 && !refreshing {
        source.push(s("  ·  Fargate", MUTED));
    }
    let summary = if let Some(error) = state.error {
        vec![bold(error, BAD)]
    } else if state.updated.is_none() {
        vec![s("Reading live and recently stopped tasks…", MUTED)]
    } else {
        let count = |phase| state.tasks.iter().filter(|t| t.phase == phase).count();
        let stopped = count(Phase::Stopped);
        let mut row = Vec::new();
        if stopped == state.tasks.len() {
            row.push(bold("Cold · no live tasks", INPUT_TINT));
        } else {
            row.push(bold(format!("{} warm", count(Phase::Warm)), GOOD));
            row.push(s(format!(" · {} starting", count(Phase::Starting)), WARN));
            let stopping = count(Phase::Stopping);
            if stopping > 0 {
                row.push(s(format!(" · {stopping} stopping"), WARN));
            }
        }
        row.push(s(format!(" · {stopped} stopped (recent)"), MUTED));
        if w >= 56 {
            row.push(s(format!(" · {}h hard limit", HARD_LIMIT / 3600), FAINT));
        }
        if w >= 90 {
            row.push(s(" · idle not reported by ECS", FAINT));
        } else if w >= 71 {
            row.push(s(" · idle unknown", FAINT));
        }
        row
    };
    frame.render_widget(
        Paragraph::new(vec![fit_line(source, w), fit_line(summary, w)]),
        inner,
    );
}

// Columns drop from the right as the terminal narrows. The full task ID and
// timestamps remain available in details, including on a short screen via Enter.
const COLUMNS: [(&str, usize); 12] = [
    ("STATE", 10),
    ("TASK", 10),
    ("AGE", 9),
    ("RUNTIME", 9),
    ("~LEFT", 9),
    ("EXIT", 6),
    ("vCPU", 6),
    ("MiB", 7),
    ("REV", 6),
    ("START UTC", 10),
    ("STOP UTC", 10),
    ("STOP CODE", 25),
];

fn table_row(cells: Spans, selected: bool, width: usize) -> Line<'static> {
    let mut spans = vec![bold(if selected { "› " } else { "  " }, ACCENT)];
    let mut room = width.saturating_sub(2);
    for (cell, (_, n)) in cells.into_iter().zip(COLUMNS) {
        if room < n - 1 && spans.len() > 2 {
            break;
        }
        let text = clip_str(&cell.content, n - 1);
        spans.push(cell.content(format!("{text:<pad$}", pad = n.min(room))));
        room = room.saturating_sub(n);
    }
    let line = fit_line(spans, width);
    if selected {
        line.style(Style::default().bg(SELECTION))
    } else {
        line
    }
}

fn vcpu(t: &Task) -> String {
    value(t.cpu.map(|units| f64::from(units) / 1024.0))
}

fn exit_color(t: &Task) -> Color {
    match t.exit {
        Some(0) => GOOD,
        Some(_) => BAD,
        None if t.code == Some("TaskFailedToStart") => BAD,
        None => MUTED,
    }
}

fn tasks(frame: &mut Frame, area: Rect, state: &Dashboard, view: &View, now: u64) {
    let mut title = Vec::new();
    for (i, name) in FILTERS.iter().enumerate() {
        if i > 0 {
            title.push(s(" · ", FAINT));
        }
        title.push(if i == view.tabs[0] {
            bold(*name, ACCENT)
        } else {
            s(*name, MUTED)
        });
    }
    let block = card(title, true);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let w = inner.width as usize;
    let selected = view.cursor[0];
    let mut rows = state.rows(view.tabs[0]).enumerate().peekable();
    if rows.peek().is_none() {
        let text = if state.error.is_some() {
            "Task status unavailable. Press r to retry."
        } else if state.updated.is_none() {
            "Waiting for ECS…"
        } else if state.tasks.is_empty() {
            "No live or recently stopped tasks. Sandboxes start on demand."
        } else {
            "No tasks in this filter."
        };
        frame.render_widget(Paragraph::new(fit_line(vec![s(text, MUTED)], w)), inner);
        return;
    }
    let mut lines = Vec::new();
    if inner.height > 1 {
        let titles = COLUMNS
            .iter()
            .map(|&(name, _)| bold(name, HEADER))
            .collect();
        lines.push(table_row(titles, false, w));
    }
    let count = (inner.height as usize).saturating_sub(lines.len());
    let first = selected.saturating_sub(count.saturating_sub(1));
    for (i, t) in rows.skip(first).take(count) {
        let (phase, color) = label(t.phase);
        let cells = vec![
            bold(phase, color),
            s(t.id[..8].to_owned(), INK),
            s(
                elapsed(t.created.and_then(|time| now.checked_sub(time))),
                MUTED,
            ),
            s(elapsed(t.runtime(now)), INK),
            s(elapsed(t.hard_left(now)), INPUT_TINT),
            s(value(t.exit), exit_color(t)),
            s(vcpu(t), MUTED),
            s(value(t.memory), MUTED),
            s(value(t.revision), MUTED),
            s(clock(t.started, true), MUTED),
            s(clock(t.stopped, true), MUTED),
            s(value(t.code), exit_color(t)),
        ];
        lines.push(table_row(cells, i == selected, w));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn details(frame: &mut Frame, area: Rect, t: &Task, now: u64, zoom: bool) {
    let (phase, color) = label(t.phase);
    let field = |key: &str, val: String| vec![s(format!("{key:<11}"), MUTED), s(val, INK)];
    let definition = t.revision.map(|n| format!("{CLUSTER}:{n}"));
    let mut metadata = vec![
        vec![
            bold(phase, color),
            s(format!(" · ECS {}", t.status), MUTED),
            s(
                if t.phase == Phase::Warm {
                    " · readiness unknown"
                } else {
                    ""
                },
                FAINT,
            ),
        ],
        field("Task", t.id.clone()),
        field("Definition", value(definition)),
        field(
            "Size",
            format!("{} vCPU · {} MiB", vcpu(t), value(t.memory)),
        ),
        vec![
            s("Exit       ", MUTED),
            s(value(t.exit), exit_color(t)),
            s(format!("  {}", t.code.unwrap_or("")), exit_color(t)),
        ],
    ];
    let left = t.hard_left(now);
    let mut limit = field("~Hard left", elapsed(left));
    if let Some(seconds) = left {
        limit.push(s("  ", MUTED));
        limit.extend(limit_bar((100 * seconds / HARD_LIMIT) as u8, 8));
    }
    let mut timeline = vec![
        field("Created", clock(t.created, false)),
        field("Started", clock(t.started, false)),
        field("Stopped", clock(t.stopped, false)),
        field("Runtime", elapsed(t.runtime(now))),
        limit,
    ];
    if zoom {
        let startup = t
            .started
            .zip(t.created)
            .and_then(|(start, created)| start.checked_sub(created));
        timeline.push(field("Startup", elapsed(startup)));
        if left.is_some() {
            timeline.push(field(
                "~Hard end",
                clock(t.started.map(|s| s + HARD_LIMIT), false),
            ));
        }
        timeline.push(vec![s("Hard limit estimated from ECS start", FAINT)]);
        timeline.push(vec![s("ECS does not report idle time", FAINT)]);
    }
    let mut panel = |area, title, rows: Vec<Spans>| {
        let block = card(vec![bold(title, HEADER)], zoom);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let lines: Vec<_> = rows
            .into_iter()
            .map(|row| fit_line(row, inner.width as usize))
            .collect();
        frame.render_widget(Paragraph::new(lines), inner);
    };
    if area.width >= SIDE_BY_SIDE {
        let [task, times] = Layout::horizontal([
            Constraint::Length((area.width / 2).max(45)),
            Constraint::Fill(1),
        ])
        .areas(area);
        panel(task, "Selected task", metadata);
        panel(times, "Lifecycle · UTC", timeline);
    } else {
        metadata.extend(timeline);
        panel(area, "Selected task · UTC", metadata);
    }
}

pub(super) fn draw(frame: &mut Frame, state: &Dashboard, view: &View, refreshing: bool) {
    let [top, body, bottom] = Layout::vertical([
        Constraint::Length(4),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(frame.area());
    header(frame, top, state, refreshing);
    // Don't advance timers on sample data or a stale snapshot.
    let now = if state.demo || state.error.is_some() {
        // Without a sample time, runtime() will suppress elapsed estimates.
        state.updated.unwrap_or(0)
    } else {
        now_unix_s()
    };
    let selected = state.rows(view.tabs[0]).nth(view.cursor[0]);
    let detail_h = if body.width >= SIDE_BY_SIDE { 7 } else { 12 };
    if let Some(task) = selected
        && (view.zoom || body.height >= detail_h + 4)
    {
        let detail = if view.zoom {
            body
        } else {
            let [list, detail] =
                Layout::vertical([Constraint::Min(0), Constraint::Length(detail_h)]).areas(body);
            tasks(frame, list, state, view, now);
            detail
        };
        details(frame, detail, task, now, view.zoom);
    } else {
        tasks(frame, body, state, view, now);
    }
    let compact = bottom.width < 64;
    let mut keys = vec![
        bold("j/k", HEADER),
        s(" task · ", MUTED),
        bold("h/l", HEADER),
        s(" filter · ", MUTED),
        bold(if compact { "z" } else { "enter" }, HEADER),
        s(
            if view.zoom {
                " list · "
            } else {
                " details · "
            },
            MUTED,
        ),
    ];
    if !state.demo {
        keys.extend([
            bold("r", HEADER),
            s(
                if compact {
                    " refresh · ".into()
                } else {
                    format!(" refresh ({}s) · ", REFRESH.as_secs())
                },
                MUTED,
            ),
        ]);
    }
    keys.extend([bold("q", HEADER), s(" quit", MUTED)]);
    frame.render_widget(
        Paragraph::new(fit_line(keys, bottom.width as usize)),
        bottom,
    );
}
