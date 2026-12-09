//! One row per session, with the accounting columns kept visible on small terminals.
use super::*;
use unicode_width::UnicodeWidthStr;

const INPUT_COLOR: ratatui::style::Color = ratatui::style::Color::Rgb(106, 213, 222);
const OUTPUT_COLOR: ratatui::style::Color = ACCENT;
const COST_COLOR: ratatui::style::Color = WARN;

struct Columns([usize; 9]);

impl Columns {
    fn new(width: usize) -> Self {
        // Keep versions, plan, and prompt on one row at normal terminal sizes.
        let (status, email, versions, plan, dir) = match width {
            148.. => (20, 24, 23, (width / 8).min(32), (width / 12).min(30)),
            110.. => (12, 20, 19, 11, 0),
            86.. => (14, 10, 19, 10, 0),
            72.. => (13, 0, 19, 10, 0),
            _ => (12, 0, 0, 0, 0),
        };
        let fixed = [status, email, versions, 13, 9, plan, dir];
        let gaps = fixed.iter().filter(|&&w| w > 0).count() + 1;
        let free = width.saturating_sub(fixed.iter().sum::<usize>() + gaps);
        let route = free.div_ceil(2).min(38);
        Self([
            status,
            email,
            versions,
            13,
            9,
            route,
            free - route,
            plan,
            dir,
        ])
    }

    fn row(
        &self,
        cells: [&str; 9],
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
            let text = clip_str(value, size);
            let pad = size.saturating_sub(text.width());
            match (heading, i) {
                (true, _) => spans.push(bold(
                    text,
                    match i {
                        3 => INPUT_COLOR,
                        4 => COST_COLOR,
                        _ => HEADER,
                    },
                )),
                (false, 3)
                    if let Some((input, output)) = text.split_once(' ')
                        && input.ends_with('↑') =>
                {
                    spans.push(s(
                        input,
                        if input.starts_with('?') {
                            MUTED
                        } else {
                            INPUT_COLOR
                        },
                    ));
                    spans.push(s(" ", MUTED));
                    spans.push(s(
                        output,
                        if output.starts_with('?') {
                            MUTED
                        } else {
                            OUTPUT_COLOR
                        },
                    ));
                }
                (false, _) => {
                    let fg = if text == "-" {
                        MUTED
                    } else {
                        match i {
                            0 => color,
                            1 => MUTED,
                            3 => INPUT_COLOR,
                            4 => COST_COLOR,
                            _ => INK,
                        }
                    };
                    spans.push(s(text, fg));
                }
            }
            if pad != 0 {
                spans.push(s(" ".repeat(pad), MUTED));
            }
        }
        fit_line(spans, width)
    }
}

pub(super) fn semver_label(raw: &str) -> Option<&str> {
    let raw = raw.trim();
    let value = raw.strip_prefix('v').unwrap_or(raw);
    semver::Version::parse(value).ok()?;
    Some(value.split_once('+').map_or(value, |(core, _)| core))
}

fn version_pair(runtime: Option<&str>, client: Option<&str>, width: usize) -> String {
    let (r, c) = (
        runtime.and_then(semver_label).unwrap_or("-"),
        client.and_then(semver_label).unwrap_or("-"),
    );
    let budget = width.saturating_sub(1);
    let left = budget
        .saturating_sub(c.width().min(budget / 2))
        .min(r.width());
    format!("{}/{}", clip_str(r, left), clip_str(c, budget - left))
}

#[test]
fn paired_versions_keep_order_and_unknowns() {
    assert_eq!(
        version_pair(Some("v1.4.0"), Some("v1.5.0"), 19),
        "1.4.0/1.5.0"
    );
    assert_eq!(version_pair(None, Some("1.5.0"), 19), "-/1.5.0");
    assert_eq!(version_pair(Some("ba4233477"), None, 19), "-/-");
    assert_eq!(version_pair(None, None, 19), "-/-");
    assert_eq!(
        version_pair(Some("1.5.0-preview.12"), Some("1.4.0"), 12),
        "1.5.0…/1.4.0"
    );
}

#[test]
fn accounting_values_use_distinct_colors_and_unknowns_stay_neutral() {
    let draw = |tokens, cost| {
        Columns::new(120).row(
            ["ok", "", "", tokens, cost, "", "", "", ""],
            120,
            false,
            GOOD,
        )
    };
    let line = draw("12K↑ 840↓", "$0.083");
    for (value, color) in [
        ("12K↑", INPUT_COLOR),
        ("840↓", OUTPUT_COLOR),
        ("$0.083", COST_COLOR),
    ] {
        assert!(
            line.spans
                .iter()
                .any(|sp| sp.content == value && sp.style.fg == Some(color))
        );
    }
    let line = draw("?↑ 0↓", "-");
    for value in ["?↑", "-"] {
        assert!(
            line.spans
                .iter()
                .any(|sp| sp.content == value && sp.style.fg == Some(MUTED))
        );
    }
}

/// Decimal units with at most three significant digits; carry 1000K into 1M.
fn compact_tokens(n: u64) -> String {
    if n < 1000 {
        return n.to_string();
    }
    let n = u128::from(n);
    let mut scale = 1000u128;
    for suffix in ["K", "M", "B", "T", "P", "E"] {
        let whole = (n + scale / 2) / scale;
        if whole < 1000 {
            let tenths = (n * 10 + scale / 2) / scale;
            return if tenths < 1000 && tenths % 10 != 0 {
                format!("{}.{}{suffix}", tenths / 10, tenths % 10)
            } else {
                format!("{whole}{suffix}")
            };
        }
        scale *= 1000;
    }
    unreachable!("u64 fits in exa units")
}

fn token_pair(input: Option<u64>, output: Option<u64>, total: Option<u64>) -> String {
    if input.is_none() && output.is_none() {
        return total
            .map(|n| format!("{} total", compact_tokens(n)))
            .unwrap_or_else(|| "-".into());
    }
    let side = |n: Option<u64>| n.map(compact_tokens).unwrap_or_else(|| "?".into());
    format!("{}↑ {}↓", side(input), side(output))
}

#[test]
fn token_pairs_use_decimal_units_and_never_guess_a_split() {
    for (n, text) in [
        (0, "0"),
        (999, "999"),
        (1000, "1K"),
        (12_345, "12.3K"),
        (999_499, "999K"),
        (999_500, "1M"),
        (1_250_000, "1.3M"),
        (2_000_000_000, "2B"),
        (u64::MAX, "18.4E"),
    ] {
        assert_eq!(compact_tokens(n), text);
    }
    assert_eq!(token_pair(Some(0), None, None), "0↑ ?↓");
    assert_eq!(token_pair(None, None, Some(1200)), "1.2K total");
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
            "RUNTIME/CLIENT",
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
        let tokens = token_pair(
            usage.and_then(|u| u.input_tokens),
            usage.and_then(|u| u.output_tokens),
            usage.and_then(|u| u.tokens),
        );
        let cost = usage.and_then(|u| u.api_cost_usd).map(cost);
        let dir = snap
            .active_workers
            .iter()
            .filter(|w| w.tenant_id == tenant && w.session_id == session)
            .max_by_key(|w| w.connected_at_unix_s)
            .and_then(|w| w.workdir.as_deref())
            .unwrap_or("-");
        let versions = version_pair(
            usage.and_then(|u| u.runtime_version.as_deref()),
            usage.and_then(|u| u.client_version.as_deref()),
            columns.0[2],
        );
        let mut line = columns.row(
            [
                &label,
                tenant_email(snap, tenant),
                &versions,
                &tokens,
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
