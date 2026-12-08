//! One row per session, with the accounting columns kept visible on small terminals.
use super::*;
use unicode_width::UnicodeWidthStr;

struct Columns([usize; 10]);

impl Columns {
    fn new(width: usize) -> Self {
        // Keep versions, plan, and prompt on one row at normal terminal sizes.
        let (status, email, client, runtime, plan, dir) = match width {
            148.. => (20, 24, 11, 11, (width / 8).min(32), (width / 12).min(30)),
            110.. => (12, 20, 9, 9, 11, 0),
            86.. => (14, 10, 9, 9, 10, 0),
            72.. => (13, 0, 9, 9, 10, 0),
            _ => (12, 0, 0, 0, 0, 0),
        };
        let fixed = [status, email, client, runtime, 8, 9, plan, dir];
        let gaps = fixed.iter().filter(|&&w| w > 0).count() + 1;
        let free = width.saturating_sub(fixed.iter().sum::<usize>() + gaps);
        let route = free.div_ceil(2).min(38);
        Self([
            status,
            email,
            client,
            runtime,
            8,
            9,
            route,
            free - route,
            plan,
            dir,
        ])
    }

    fn row(
        &self,
        cells: [&str; 10],
        width: usize,
        heading: bool,
        color: ratatui::style::Color,
    ) -> Line<'static> {
        let mut spans = Vec::new();
        for (i, (&size, value)) in self.0.iter().zip(cells).enumerate() {
            if size == 0 {
                continue;
            }
            if !spans.is_empty() {
                spans.push(s(" ", MUTED));
            }
            let mut value = clip_str(value, size);
            let pad = size.saturating_sub(UnicodeWidthStr::width(value.as_str()));
            value.extend(std::iter::repeat_n(' ', pad));
            spans.push(if heading {
                bold(value, HEADER)
            } else {
                s(
                    value,
                    if i == 0 {
                        color
                    } else if i == 1 {
                        MUTED
                    } else {
                        INK
                    },
                )
            });
        }
        fit_line(spans, width)
    }
}

fn tokens(n: u64) -> String {
    if n < 100_000_000 {
        n.to_string()
    } else if n < 1_000_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else {
        format!("{:.1e}", n)
    }
}

fn cost(n: f64) -> String {
    if !n.is_finite() || n < 0.0 {
        return "-".into();
    }
    if n > 0.0 && n < 0.001 {
        return "<$0.001".into();
    }
    if n < 1.0 && n > 0.0 {
        format!("${n:.3}")
    } else {
        format!("${n:.2}")
    }
}

pub(super) fn session_lines(
    snap: &GatewayStatusSnapshot,
    width: usize,
    height: usize,
    cursor: usize,
    focused: bool,
    now: u64,
) -> Vec<Line<'static>> {
    let columns = Columns::new(width);
    let mut lines = vec![columns.row(
        [
            "SESSION STATUS",
            "TENANT EMAIL",
            "CLIENT",
            "RUNTIME",
            "TOKENS",
            "API EST $",
            "PROVIDER/MODEL",
            "LAST PROMPT",
            "PLAN TITLE",
            "DIR / REPO",
        ],
        width,
        true,
        HEADER,
    )];
    let live = live_sessions(snap);
    // Old gateways only report recent turns. They establish session identity, not time of closure.
    let mut offline = std::collections::BTreeMap::new();
    for t in &snap.recent_turns {
        offline.insert((t.tenant_id.as_str(), t.session_id.as_str()), None);
    }
    for c in &snap.closed_sessions {
        offline.insert(
            (c.tenant_id.as_str(), c.session_id.as_str()),
            c.closed_at_unix_s,
        );
    }
    offline.retain(|key, _| !live.contains(key));
    let mut offline: Vec<_> = offline.into_iter().collect();
    offline.sort_by_key(|(_, ended)| std::cmp::Reverse(*ended));
    let count = live.len() + offline.len();
    if count == 0 {
        lines.push(fit_line(vec![s("No sessions recorded.", MUTED)], width));
        return lines;
    }
    let selected = cursor.min(count - 1);
    let first = (selected + 1).saturating_sub(height);
    for (idx, ((tenant, session), status, age)) in live
        .into_iter()
        .map(|key| (key, "live", "-".into()))
        .chain(offline.into_iter().map(|(key, ended)| match ended {
            Some(ts) => (key, "closed", fmt_uptime(now.saturating_sub(ts))),
            None => (key, "offline", "unknown".into()),
        }))
        .enumerate()
        .skip(first)
        .take(height)
    {
        let (label, color) = match status {
            "live"
                if snap
                    .working_sessions
                    .iter()
                    .flatten()
                    .any(|(t, s)| t == tenant && s == session) =>
            {
                static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
                let frames = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
                let frame = (START.get_or_init(Instant::now).elapsed().as_millis() / 150)
                    % frames.len() as u128;
                (format!("{} Working", frames[frame as usize]), GOOD)
            }
            "live" if snap.working_sessions.is_some() || snap.active_turns == 0 => {
                (idle::label(snap, tenant, session, now), INK)
            }
            "live" => ("● Connected".into(), INK),
            "closed" => (format!("Closed {age} ago"), MUTED),
            _ if width < 72 => ("Offline (?)".into(), MUTED),
            _ => ("Offline · unknown".into(), MUTED),
        };
        let usage = snap
            .session_usage
            .iter()
            .find(|u| u.tenant_id == tenant && u.session_id == session);
        let provider = if let Some(usage) = usage {
            usage.provider.as_deref()
        } else {
            snap.recent_turns
                .iter()
                .filter(|t| t.tenant_id == tenant && t.session_id == session)
                .max_by_key(|t| t.at_unix_s)
                .map(|t| t.provider.as_str())
        };
        let route = match (provider, usage.and_then(|u| u.model.as_deref())) {
            (Some(p), Some(m)) => format!("{p}/{m}"),
            (Some(p), None) => p.into(),
            (None, Some(m)) => m.into(),
            _ => "-".into(),
        };
        let tokens = usage.and_then(|u| u.tokens).map(tokens);
        let cost = usage.and_then(|u| u.api_cost_usd).map(cost);
        let dir = snap
            .active_workers
            .iter()
            .filter(|w| w.tenant_id == tenant && w.session_id == session)
            .max_by_key(|w| w.connected_at_unix_s)
            .and_then(|w| w.workdir.as_deref())
            .unwrap_or("-");
        let mut line = columns.row(
            [
                &label,
                tenant_email(snap, tenant),
                usage
                    .and_then(|u| u.client_version.as_deref())
                    .unwrap_or("-"),
                usage
                    .and_then(|u| u.runtime_version.as_deref())
                    .unwrap_or("-"),
                tokens.as_deref().unwrap_or("-"),
                cost.as_deref().unwrap_or("-"),
                &route,
                usage.and_then(|u| u.last_prompt.as_deref()).unwrap_or("-"),
                usage.and_then(|u| u.plan_title.as_deref()).unwrap_or("-"),
                dir,
            ],
            width,
            false,
            color,
        );
        if focused && idx == selected {
            line = line.style(Style::default().bg(SELECTION));
        }
        lines.push(line);
    }
    lines
}
