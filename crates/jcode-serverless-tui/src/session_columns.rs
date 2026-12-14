//! One row per session, with the accounting columns kept visible on small terminals.
use super::*;
use unicode_width::UnicodeWidthStr;

pub(super) fn account_age(now: u64, created: Option<u64>) -> String {
    match created
        .filter(|&t| t > 0)
        .and_then(|t| now.checked_sub(t))
        .map(|s| s / 86400)
    {
        None => "-".into(),
        Some(0) => "<1d".into(),
        Some(days) if days >= 1000 => format!("{}y", days / 365),
        Some(days) => format!("{days}d"),
    }
}

/// Color for a tenant email/age label: red for brand-new accounts, warming
/// through orange and yellow to green as the account matures.
/// Newest flagship generation per big-three vendor as (prefix, major, minor).
/// Bump these when a new generation ships.
const LATEST_MODEL_VERSIONS: [(&str, u32, u32); 3] =
    [("claude-", 5, 5), ("gpt-", 6, 1), ("gemini-", 4, 0)];

/// Extracts the vendor prefix and (major, minor) version from a model id such
/// as `claude-opus-5-5`, `gpt-6.1-sol`, or `gemini-4-neon-low`.
fn model_version(model: &str) -> Option<(&'static str, u32, u32)> {
    let lower = model.trim().to_ascii_lowercase();
    let lower = lower.rsplit('/').next().unwrap_or(&lower);
    let (prefix, rest) = LATEST_MODEL_VERSIONS
        .iter()
        .find_map(|(p, ..)| lower.strip_prefix(p).map(|r| (*p, r)))?;
    let mut parts = rest.split(['-', '.']);
    // Claude ids put the family first (`opus-5-5`); skip non-numeric words.
    let major = parts.by_ref().find_map(|t| t.parse::<u32>().ok())?;
    let minor = parts
        .next()
        .and_then(|t| t.parse::<u32>().ok().filter(|n| *n < 100))
        .unwrap_or(0);
    Some((prefix, major, minor))
}

/// Green for the newest generation from Anthropic, OpenAI, or Google, amber
/// for an older generation from those vendors, plain ink otherwise.
pub(super) fn model_color(model: &str) -> ratatui::style::Color {
    let Some((prefix, major, minor)) = model_version(model) else {
        return INK;
    };
    let latest = LATEST_MODEL_VERSIONS
        .iter()
        .find(|(p, ..)| *p == prefix)
        .map(|(_, a, b)| (*a, *b));
    if latest.is_some_and(|l| (major, minor) >= l) {
        GOOD
    } else {
        WARN
    }
}

pub(super) fn age_color(age: &str) -> ratatui::style::Color {
    use ratatui::style::Color;
    let days = match age.trim() {
        "<1d" => 0,
        a if a.ends_with('y') => 365,
        a => match a.strip_suffix('d').and_then(|d| d.parse::<u64>().ok()) {
            Some(d) => d,
            None => return INK,
        },
    };
    match days {
        0..=1 => BAD,
        2..=6 => Color::Rgb(255, 150, 90),
        7..=29 => WARN,
        30..=89 => Color::Rgb(180, 220, 110),
        _ => GOOD,
    }
}

/// Closed sessions are gray when they ended normally, red when the last turn
/// failed or prompts were accepted but no turn ever completed.
pub(super) fn is_onboarding_session(
    snap: &GatewayStatusSnapshot,
    tenant: &str,
    session: &str,
) -> bool {
    snap.onboarding
        .iter()
        .any(|o| o.tenant_id == tenant && o.onboarding_sessions.iter().any(|s| s == session))
}

pub(super) fn closed_status_color(
    usage: Option<&jcode_serverless::gateway::SessionUsageSnapshot>,
) -> ratatui::style::Color {
    let Some(u) = usage else { return MUTED };
    let never_answered = u.last_prompt.is_some()
        && u.tokens.is_none()
        && u.input_tokens.is_none()
        && u.output_tokens.is_none();
    if u.last_error.is_some() || never_answered {
        BAD
    } else {
        MUTED
    }
}

const INPUT_COLOR: ratatui::style::Color = INPUT_TINT;
const COST_COLOR: ratatui::style::Color = WARN;
/// Separates model and provider inside the shared route cell.
const ROUTE_SEP: char = '\u{1f}';

struct Columns([usize; 21]);

/// Display order: the runtime kind sits right after session status and the
/// client build provenance, main-branch and auto-update flags right after versions.
const ORDER: [usize; 21] = [
    0, 15, 1, 2, 19, 16, 17, 18, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 20,
];

impl Columns {
    fn new(width: usize) -> Self {
        // Keep versions, plan, and prompt on one row at normal terminal sizes.
        let (status, email, versions, plan, dir) = match width {
            148.. => (16, 25, 16, 10, 10),
            110.. => (10, 25, 15, 10, 0),
            86.. => (14, 10, 19, 10, 0),
            72.. => (13, 0, 19, 10, 0),
            _ => (12, 0, 0, 0, 0),
        };
        let os = if width >= 72 { 5 } else { 0 };
        let (hours, sub) = if width >= 180 { (16, 14) } else { (0, 0) };
        let exec = if width >= 150 { 16 } else { 0 };
        let hardware = if width >= 210 { 13 } else { 0 };
        let tokens = if width >= 110 { 11 } else { 13 };
        let runtime = if width >= 200 { 10 } else { 0 };
        let resources = if width >= 150 { 16 } else { 0 };
        let fixed = [
            status, email, versions, tokens, 9, plan, os, dir, hours, sub, exec, hardware, runtime,
        ];
        // The build column only appears when the error preview can spare it.
        let spare = width
            .saturating_sub(fixed.iter().sum::<usize>() + fixed.iter().filter(|&&w| w > 0).count())
            / 3;
        let build = if width >= 200 && spare.min(46) >= runtime + 1 + 12 + 11 {
            11
        } else {
            0
        };
        let fixed = [
            status, email, versions, tokens, 9, plan, os, dir, hours, sub, exec, hardware, runtime,
            build,
        ];
        let gaps = fixed.iter().filter(|&&w| w > 0).count() + 1;
        let free = width.saturating_sub(fixed.iter().sum::<usize>() + gaps);
        // Make room for an error preview without crowding out accounting on small terminals.
        // Main-branch and auto-update flags sit next to the client version.
        let (main, auto) = if width >= 148 { (4, 4) } else { (0, 0) };
        // Runtime, build, and flag columns borrow from the error preview, not the prompt.
        let borrowed = [runtime, build, main, auto, resources]
            .iter()
            .map(|&w| w + usize::from(w > 0))
            .sum::<usize>();
        let free = free + borrowed;
        let error = if width >= 110 {
            (free / 3).clamp(11, 46).saturating_sub(borrowed).max(11)
        } else {
            0
        };
        let free = free - borrowed;
        let free = free.saturating_sub(error + usize::from(error > 0));
        let route = if width >= 110 && free >= 23 {
            (free * 2 / 3).max(14)
        } else {
            free.div_ceil(2)
        }
        .min(44);
        Self([
            status,
            email,
            versions,
            tokens,
            9,
            route,
            free - route,
            plan,
            os,
            dir,
            hours,
            sub,
            exec,
            hardware,
            error,
            runtime,
            build,
            main,
            auto,
            resources,
            0,
        ])
    }

    fn accounts(width: usize) -> Self {
        let os = if width >= 84 { 7 } else { 0 };
        let status = if width >= 86 { 13 } else { 0 };
        let quota = if width >= 55 { 16 } else { 12 };
        let sub = if width >= 55 { 12 } else { 8 };
        let hardware = 12;
        let gaps = 3 + usize::from(os > 0) + usize::from(status > 0);
        let free = width.saturating_sub(os + status + quota + sub + hardware + gaps);
        let feedback = if free >= 25 {
            (free / 3).max(8).max(free.saturating_sub(46))
        } else {
            0
        };
        let email = free
            .saturating_sub(feedback + usize::from(feedback > 0))
            .min(45);
        Self([
            status, email, 0, 0, 0, 0, 0, 0, os, 0, quota, sub, 0, hardware, 0, 0, 0, 0, 0, 0,
            feedback,
        ])
    }
    fn environments(width: usize) -> Self {
        let status = if width >= 82 { 14 } else { 0 };
        let versions = if width >= 82 { 20 } else { 0 };
        let dir = if width >= 105 { (width / 6).min(30) } else { 0 };
        let os = 7;
        let runtime = if width >= 82 { 10 } else { 0 };
        let gaps = 2
            + usize::from(status > 0)
            + usize::from(versions > 0)
            + usize::from(dir > 0)
            + usize::from(runtime > 0);
        let free = width.saturating_sub(status + versions + dir + os + runtime + gaps);
        let email = (free / 2).min(36);
        Self([
            status,
            email,
            versions,
            0,
            0,
            0,
            0,
            0,
            os,
            dir,
            0,
            0,
            free - email,
            0,
            0,
            runtime,
            0,
            0,
            0,
            0,
            0,
        ])
    }
    fn row(
        &self,
        age: &str,
        cells: [&str; 21],
        width: usize,
        heading: bool,
        color: ratatui::style::Color,
        route_color: ratatui::style::Color,
        hours_color: ratatui::style::Color,
        prompt_count: Option<u64>,
        version_colors: [ratatui::style::Color; 2],
    ) -> Line<'static> {
        let mut spans = Vec::new();
        let show_age = self.0[1] >= 19;
        for i in ORDER {
            let (size, value) = (self.0[i], cells[i]);
            if size == 0 {
                continue;
            }
            if !spans.is_empty() {
                spans.push(s(" ", MUTED));
            }
            if !heading
                && i == 6
                && let Some(n) = prompt_count
            {
                let prefix = clip_str(&format!("{n}>"), size);
                let remaining = size - prefix.width();
                spans.push(bold(
                    prefix,
                    match n {
                        0..=9 => BAD,
                        10..=49 => WARN,
                        _ => GOOD,
                    },
                ));
                if remaining > 0 {
                    let preview = if value == "-" {
                        String::new()
                    } else {
                        clip_str(value, remaining - 1)
                    };
                    let pad = remaining - 1 - preview.width();
                    spans.push(s(" ", MUTED));
                    spans.push(s(preview, INK));
                    spans.push(s(" ".repeat(pad), MUTED));
                }
                continue;
            }
            // Model and provider share one slot as two sub-columns (model gets 3/5).
            if i == 5
                && let Some((model, provider)) = value.split_once(ROUTE_SEP)
            {
                // Providers are short names; models get everything else.
                let provider_w = (size.saturating_sub(1) / 2).min(10);
                let model_w = size.saturating_sub(provider_w + 1);
                for (j, (text, w)) in [(model, model_w), (provider, provider_w)]
                    .into_iter()
                    .enumerate()
                {
                    if j == 1 {
                        if w == 0 {
                            break;
                        }
                        spans.push(s(" ", MUTED));
                    }
                    let text = clip_str(text, w);
                    let pad = w.saturating_sub(text.width());
                    let fg = match (heading, j) {
                        (true, _) => HEADER,
                        _ if text == "-" => MUTED,
                        (false, 0) => model_color(model),
                        _ => route_color,
                    };
                    spans.push(if heading { bold(text, fg) } else { s(text, fg) });
                    if pad != 0 {
                        spans.push(s(" ".repeat(pad), MUTED));
                    }
                }
                continue;
            }
            let size = if i == 1 && show_age { size - 5 } else { size };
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
                (false, 2) if let Some((runtime, client)) = text.split_once('/') => {
                    spans.push(s(runtime, version_colors[0]));
                    spans.push(s("/", MUTED));
                    spans.push(s(client, version_colors[1]));
                }
                (false, 3)
                    if let Some((input, output)) = text.split_once(' ')
                        && input.ends_with('↑') =>
                {
                    spans.push(s(input, token_volume_color(input, INPUT_STEPS)));
                    spans.push(s(" ", MUTED));
                    spans.push(s(output, token_volume_color(output, OUTPUT_STEPS)));
                }
                (false, _) => {
                    let fg = if text == "-" {
                        MUTED
                    } else {
                        match i {
                            0 => color,
                            1 => age_color(age),
                            3 => token_volume_color(value, INPUT_STEPS),
                            4 => cost_volume_color(value),
                            13 => COST_COLOR,
                            16 => build_color(value),
                            17 | 18 => flag_color(value),
                            5 => route_color,
                            7 | 12 => ACCENT,
                            8 => INPUT_COLOR,
                            9 => HEADER,
                            10 => hours_color,
                            11 => match value {
                                "free" => WARN,
                                "plus" | "pro" | "max" | "ultra" | "flagship" => GOOD,
                                _ => ACCENT,
                            },
                            14 => BAD,
                            15 => ACCENT,
                            19 => resource_color(value),
                            _ => INK,
                        }
                    };
                    spans.push(s(text, fg));
                }
            }
            if pad != 0 {
                spans.push(s(" ".repeat(pad), MUTED));
            }
            if i == 1 && show_age {
                let cell = format!(" {:<4}", clip_str(age, 4));
                spans.push(if heading {
                    bold(cell, HEADER)
                } else {
                    s(cell, age_color(age))
                });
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

/// Self-reported build provenance carried as semver build metadata on the
/// client version: `release.<hash>`, `<hash>` (clean source), `<hash>.dirty`.
/// Display only. A modified client can claim anything.
fn build_label(client_version: Option<&str>) -> String {
    let Some(raw) = client_version else {
        return "-".into();
    };
    let Some((_, meta)) = raw.split_once('+') else {
        return "?".into();
    };
    let parts: Vec<&str> = meta
        .split('.')
        .filter(|p| !FLAGS.iter().any(|(y, n)| p == y || p == n))
        .collect();
    let short = |h: &str| h.chars().take(7).collect::<String>();
    match parts.as_slice() {
        ["release", hash] => format!("rel {}", short(hash)),
        [hash, "dirty"] => format!("mod {}", short(hash)),
        [hash] if !hash.is_empty() => format!("src {}", short(hash)),
        _ => "?".into(),
    }
}

/// Client flags appended to provenance metadata (see `jcode_build_meta`).
/// Each flag is always sent as a positive or negative marker.
const FLAGS: [(&str, &str); 2] = [("main", "branch"), ("au", "noau")];

/// `yes`/`no` for a client flag, `-` when unknown (no client version, or an
/// older client that predates flag reporting).
fn client_flag(client_version: Option<&str>, flag: &str) -> &'static str {
    let Some((_, meta)) = client_version.and_then(|v| v.split_once('+')) else {
        return "-";
    };
    let parts: Vec<&str> = meta.split('.').collect();
    if flag == "main" && parts.contains(&"dirty") {
        // Uncommitted changes: not an unmodified main build.
        return "no";
    }
    let negative = FLAGS
        .iter()
        .find(|(y, _)| *y == flag)
        .map_or("", |(_, n)| n);
    if parts.contains(&flag) {
        "yes"
    } else if parts.contains(&negative) {
        "no"
    } else if flag == "main" && parts.first() == Some(&"release") {
        // Release builds always come from main.
        "yes"
    } else {
        // Older clients that predate flag reporting.
        "?"
    }
}

fn flag_color(value: &str) -> ratatui::style::Color {
    match value {
        "yes" => GOOD,
        "no" => WARN,
        _ => MUTED,
    }
}

fn build_color(label: &str) -> ratatui::style::Color {
    if label.starts_with("rel ") {
        GOOD
    } else if label.starts_with("src ") {
        ACCENT
    } else if label.starts_with("mod ") {
        WARN
    } else {
        MUTED
    }
}

#[test]
fn build_labels_classify_self_reported_provenance() {
    assert_eq!(build_label(None), "-");
    assert_eq!(build_label(Some("1.5.0")), "?");
    assert_eq!(build_label(Some("1.6.0+release.93e856519")), "rel 93e8565");
    assert_eq!(build_label(Some("1.6.0+93e856519")), "src 93e8565");
    assert_eq!(build_label(Some("1.6.0+93e856519.dirty")), "mod 93e8565");
    assert_eq!(build_color("mod 93e8565"), WARN);
    assert_eq!(build_color("?"), MUTED);
    assert_eq!(build_label(Some("1.6.0+93e856519.main.au")), "src 93e8565");
    assert_eq!(client_flag(Some("1.6.0+93e856519.main.au"), "main"), "yes");
    assert_eq!(client_flag(Some("1.6.0+93e856519.main.noau"), "au"), "no");
    assert_eq!(client_flag(Some("1.6.0+93e856519.branch.au"), "main"), "no");
    assert_eq!(
        client_flag(Some("1.6.0+93e856519.dirty.main.au"), "main"),
        "no"
    );
    assert_eq!(client_flag(Some("1.6.0+release.93e8565.au"), "main"), "yes");
    assert_eq!(client_flag(Some("1.6.0+93e856519"), "au"), "?");
    assert_eq!(client_flag(None, "au"), "-");
}

fn os_label(raw: &str) -> &str {
    match raw {
        "windows" => "Windows",
        "linux" => "Linux",
        "macos" => "macOS",
        "freebsd" => "FreeBSD",
        other => other,
    }
}

fn freshness(raw: Option<&str>, baseline: Option<&str>) -> ratatui::style::Color {
    let parse = |s: Option<&str>| {
        s.and_then(semver_label)
            .and_then(|v| semver::Version::parse(v).ok())
    };
    let (Some(version), Some(stable)) = (parse(raw), parse(baseline)) else {
        return MUTED;
    };
    if !stable.pre.is_empty() {
        return MUTED;
    }
    // Green when at or ahead of the latest release at the time, then yellow,
    // orange, red as the client falls further behind.
    if version.cmp_precedence(&stable) != std::cmp::Ordering::Less {
        return GOOD;
    }
    let minors_behind = if version.major < stable.major {
        u64::MAX
    } else {
        stable.minor.saturating_sub(version.minor)
    };
    match minors_behind {
        0 => WARN,
        1 => ratatui::style::Color::Rgb(255, 150, 90),
        _ => BAD,
    }
}

/// Newest stable release any session observed, used when a session's own
/// baseline is unknown (gateway had no fresh release info at the time).
fn newest_baseline(snap: &GatewayStatusSnapshot) -> Option<&str> {
    snap.session_usage
        .iter()
        .filter_map(|u| u.stable_version_at_use.as_deref())
        .max_by_key(|v| semver_label(v).and_then(|v| semver::Version::parse(v).ok()))
}

#[test]
fn freshness_uses_release_at_acceptance_not_lexical_order_or_build_metadata() {
    for (version, color) in [
        ("1.10.0+build", GOOD),
        ("1.10.1", GOOD),
        ("1.9.3", ratatui::style::Color::Rgb(255, 150, 90)),
        ("1.8.0", BAD),
        ("0.99.0", BAD),
        ("1.11.0-dev", GOOD),
        ("1.10.0-rc.1", WARN),
        ("012345abc", MUTED),
    ] {
        assert_eq!(freshness(Some(version), Some("1.10.0")), color);
    }
    assert_eq!(freshness(Some("1.0.0"), None), MUTED);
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
            "-",
            [
                "ok", "", "", tokens, cost, "", "", "", "", "", "", "", "", "", "", "", "", "", "",
                "", "",
            ],
            120,
            false,
            GOOD,
            MUTED,
            MUTED,
            None,
            [MUTED; 2],
        )
    };
    let line = draw("12K↑ 840↓", "$0.083");
    for (value, color) in [("12K↑", BAD), ("840↓", BAD), ("$0.083", BAD)] {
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

/// Heat thresholds (light, moderate, heavy). Output is far smaller than input
/// for agent sessions, so it gets its own scale.
const INPUT_STEPS: [u64; 2] = [100_000, 1_000_000];
const OUTPUT_STEPS: [u64; 2] = [2_000, 20_000];

/// Parse a compact token count such as `12.3K↑` back into an approximate value.
fn parse_compact_tokens(text: &str) -> Option<u64> {
    let t = text.trim_end_matches(['↑', '↓']).trim_end_matches(" total");
    let (num, mult) = match t.chars().last()? {
        'K' => (&t[..t.len() - 1], 1e3),
        'M' => (&t[..t.len() - 1], 1e6),
        'B' => (&t[..t.len() - 1], 1e9),
        'T' => (&t[..t.len() - 1], 1e12),
        'E' => (&t[..t.len() - 1], 1e18),
        _ => (t, 1.0),
    };
    num.parse::<f64>().ok().map(|n| (n * mult) as u64)
}

/// Token cells are colored by volume: red (low), yellow, green (high).
pub(super) fn token_volume_color(text: &str, steps: [u64; 2]) -> ratatui::style::Color {
    match parse_compact_tokens(text) {
        None => MUTED,
        Some(n) if n < steps[0] => BAD,
        Some(n) if n < steps[1] => WARN,
        Some(_) => GOOD,
    }
}

/// Cost cells follow the same convention as tokens: more usage is greener.
pub(super) fn cost_volume_color(text: &str) -> ratatui::style::Color {
    match text
        .trim_start_matches('<')
        .trim_start_matches('$')
        .parse::<f64>()
    {
        Ok(n) if n < 0.10 => BAD,
        Ok(n) if n < 1.0 => WARN,
        Ok(_) => GOOD,
        Err(_) => MUTED,
    }
}

#[test]
fn token_cells_heat_by_volume() {
    assert_eq!(token_volume_color("?↑", INPUT_STEPS), MUTED);
    assert_eq!(token_volume_color("20.5K↑", INPUT_STEPS), BAD);
    assert_eq!(token_volume_color("485K↑", INPUT_STEPS), WARN);
    assert_eq!(token_volume_color("3.5M↑", INPUT_STEPS), GOOD);
    assert_eq!(token_volume_color("15↓", OUTPUT_STEPS), BAD);
    assert_eq!(token_volume_color("61.2K↓", OUTPUT_STEPS), GOOD);
    assert_eq!(token_volume_color("20.5K total", INPUT_STEPS), BAD);
    assert_eq!(cost_volume_color("$0.025"), BAD);
    assert_eq!(cost_volume_color("<$0.001"), BAD);
    assert_eq!(cost_volume_color("$0.581"), WARN);
    assert_eq!(cost_volume_color("$10.67"), GOOD);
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

fn quota_hours(seconds: u64) -> String {
    if seconds == 0 {
        return "0h".into();
    }
    if seconds < 360 {
        return "<0.1h".into();
    }
    let tenths = seconds / 360;
    if tenths % 10 == 0 {
        format!("{}h", tenths / 10)
    } else {
        format!("{}.{}h", tenths / 10, tenths % 10)
    }
}

#[derive(Clone, Copy)]
pub(super) enum SessionPage {
    Activity,
    Accounts,
    Environments,
}
#[cfg(test)]
pub(super) fn session_lines(
    snap: &GatewayStatusSnapshot,
    width: usize,
    height: usize,
    cursor: usize,
    focused: bool,
    now: u64,
) -> Vec<Line<'static>> {
    render_session_rows(
        snap,
        width,
        height,
        cursor,
        focused,
        now,
        SessionPage::Activity,
        None,
    )
}

#[cfg(test)]
pub(super) fn account_lines(
    snap: &GatewayStatusSnapshot,
    width: usize,
    height: usize,
    cursor: usize,
    focused: bool,
    now: u64,
) -> Vec<Line<'static>> {
    render_session_rows(
        snap,
        width,
        height,
        cursor,
        focused,
        now,
        SessionPage::Accounts,
        None,
    )
}

type SessionKey<'a> = (&'a str, &'a str);

/// Row order shared by rendering and Enter: live sessions, then most recently closed.
fn session_order(
    snap: &GatewayStatusSnapshot,
) -> (
    std::collections::BTreeSet<SessionKey<'_>>,
    Vec<(SessionKey<'_>, Option<u64>)>,
) {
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
    (live, offline)
}

/// `(tenant, session)` of the row under `cursor` on the session pages.
pub(super) fn selected_session(
    snap: &GatewayStatusSnapshot,
    cursor: usize,
) -> Option<(String, String)> {
    let (live, offline) = session_order(snap);
    let count = live.len() + offline.len();
    let (t, s) = live
        .into_iter()
        .chain(offline.into_iter().map(|(key, _)| key))
        .nth(cursor.min(count.checked_sub(1)?))?;
    Some((t.to_owned(), s.to_owned()))
}

pub(super) fn render_session_rows(
    snap: &GatewayStatusSnapshot,
    width: usize,
    height: usize,
    cursor: usize,
    focused: bool,
    now: u64,
    page: SessionPage,
    host: Option<&AwsHostStatus>,
) -> Vec<Line<'static>> {
    let columns = match page {
        SessionPage::Activity => Columns::new(width),
        SessionPage::Accounts => Columns::accounts(width),
        SessionPage::Environments => Columns::environments(width),
    };
    let mut lines = vec![columns.row(
        "AGE",
        [
            "SESSION STATUS",
            "TENANT EMAIL",
            "RUNTIME/CLIENT",
            "TOKENS",
            "API EST $",
            "MODEL\u{1f}PROVIDER",
            "LAST PROMPT",
            "PLAN TITLE",
            if columns.0[8] < 7 { "OS" } else { "LOCAL OS" },
            "DIR / REPO",
            "HOURS LEFT/TOTAL",
            "SUBSCRIPTION",
            "EXEC ENV",
            "EC2 EST $/H",
            "LAST ERROR",
            "RUNTIME",
            "BUILD",
            "MAIN",
            "AUTO",
            "CPU% RAM DISK",
            "FEEDBACK",
        ],
        width,
        true,
        HEADER,
        MUTED,
        MUTED,
        None,
        [MUTED; 2],
    )];
    let (live, offline) = session_order(snap);
    let count = live.len() + offline.len();
    if count == 0 {
        lines.push(fit_line(vec![s("No sessions recorded.", MUTED)], width));
        return lines;
    }
    let selected = cursor.min(count - 1);
    let last_error = |tenant: &str, session: &str| {
        snap.session_usage
            .iter()
            .find(|u| u.tenant_id == tenant && u.session_id == session)
            .and_then(|u| u.last_error.as_ref())
    };
    let feedback = |tenant: &str| {
        if !matches!(page, SessionPage::Accounts) {
            return None;
        }
        let rating = snap
            .onboarding
            .iter()
            .find(|o| o.tenant_id == tenant)?
            .feedback
            .as_ref()?;
        Some(match rating.rating {
            Some(score) => format!("{score}/5 {}", rating.comment),
            None => rating.comment.clone(),
        })
    };
    let selected_feedback = if focused && height >= 2 && matches!(page, SessionPage::Accounts) {
        live.iter()
            .chain(offline.iter().map(|(key, _)| key))
            .nth(selected)
            .and_then(|(t, _)| feedback(t))
    } else {
        None
    };
    // Selecting a row reveals a full-width preview, also available on narrow screens.
    let detail = (focused && matches!(page, SessionPage::Activity) && height >= 2)
        .then(|| {
            live.iter()
                .chain(offline.iter().map(|(key, _)| key))
                .nth(selected)
        })
        .flatten()
        .and_then(|(t, s)| last_error(t, s));
    let height =
        height.saturating_sub(usize::from(detail.is_some() || selected_feedback.is_some()));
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
                (idle::label(snap, tenant, session, now), WARN)
            }
            "live" => ("● Connected".into(), INPUT_TINT),
            "closed" => (
                format!("Closed {age} ago"),
                closed_status_color(
                    snap.session_usage
                        .iter()
                        .find(|u| u.tenant_id == tenant && u.session_id == session),
                ),
            ),
            _ if width < 72 => ("Offline (?)".into(), BAD),
            _ => ("Offline · unknown".into(), BAD),
        };
        // Gateway-proven onboarding session (tenant had never completed a turn).
        // Marked on the email so the status column keeps its full width.
        let email = if is_onboarding_session(snap, tenant, session) {
            format!("◆ {}", tenant_email(snap, tenant))
        } else {
            tenant_email(snap, tenant).to_owned()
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
            (Some(p), Some(m)) => format!("{m}{ROUTE_SEP}{p}"),
            (Some(p), None) => format!("-{ROUTE_SEP}{p}"),
            (None, Some(m)) => format!("{m}{ROUTE_SEP}-"),
            _ => format!("-{ROUTE_SEP}-"),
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
        let baseline = usage
            .and_then(|u| u.stable_version_at_use.as_deref())
            .or_else(|| newest_baseline(snap));
        let versions = version_pair(
            usage.and_then(|u| u.runtime_version.as_deref()),
            usage.and_then(|u| u.client_version.as_deref()),
            columns.0[2],
        );
        let entitlement = snap
            .tenant_entitlements
            .iter()
            .find(|e| e.tenant_id == tenant);
        let quota = match entitlement.map(|e| (e.remaining_seconds, e.limit_seconds)) {
            Some((Some(left), Some(total))) => {
                format!("{}/{}", quota_hours(left), quota_hours(total))
            }
            Some((None, Some(total))) => format!("-/{}", quota_hours(total)),
            _ => "-".into(),
        };
        let hardware = if columns.0[13] > 0 {
            cost::tenant_compute_usd_per_hour(snap, host, tenant)
                .map(|v| format!("${v:.5}"))
                .unwrap_or_else(|| "-".into())
        } else {
            String::new()
        };
        let resources = session_resources(snap, tenant, session);
        let env_name = usage.and_then(|u| u.execution_env.as_deref());
        let env_label = match (env_name, usage.and_then(|u| u.execution_env_local)) {
            (Some(name), Some(local)) => {
                format!("[{}] {name}", if local { "local" } else { "remote" })
            }
            (name, None) => name.unwrap_or("-").to_owned(),
            (None, Some(_)) => "-".to_owned(),
        };
        let error_cell = usage
            .and_then(|u| u.last_error.as_ref())
            .map(|e| format!("{} ago {}", error_age(now, e.at_unix_s), e.message));
        let mut line = columns.row(
            &account_age(now, entitlement.and_then(|e| e.account_created_at_unix_s)),
            [
                &label,
                &email,
                &versions,
                &tokens,
                cost.as_deref().unwrap_or("-"),
                &route,
                usage.and_then(|u| u.last_prompt.as_deref()).unwrap_or("-"),
                usage.and_then(|u| u.plan_title.as_deref()).unwrap_or("-"),
                usage
                    .and_then(|u| u.client_os.as_deref())
                    .map(os_label)
                    .unwrap_or("-"),
                dir,
                &quota,
                entitlement.and_then(|e| e.plan.as_deref()).unwrap_or("-"),
                &env_label,
                &hardware,
                error_cell.as_deref().unwrap_or("-"),
                // Gateway sessions run here even when EXEC ENV points to a local worker.
                "serverless",
                &build_label(usage.and_then(|u| u.client_version.as_deref())),
                client_flag(usage.and_then(|u| u.client_version.as_deref()), "main"),
                client_flag(usage.and_then(|u| u.client_version.as_deref()), "au"),
                &resources,
                feedback(tenant).as_deref().unwrap_or("-"),
            ],
            width,
            false,
            color,
            provider.map_or(MUTED, provider_color),
            entitlement
                .and_then(|e| {
                    let (left, total) = (e.remaining_seconds?, e.limit_seconds?);
                    if total == 0 {
                        return Some(if left == 0 { BAD } else { MUTED });
                    }
                    Some(health_color(
                        (100 * u128::from(left.min(total))).div_ceil(u128::from(total)) as u8,
                    ))
                })
                .unwrap_or(MUTED),
            usage.and_then(|u| u.prompt_count),
            [
                freshness(usage.and_then(|u| u.runtime_version.as_deref()), baseline),
                freshness(usage.and_then(|u| u.client_version.as_deref()), baseline),
            ],
        );
        if focused && idx == selected {
            line = line.style(Style::default().bg(SELECTION));
        }
        lines.push(line);
    }
    if let Some(value) = selected_feedback {
        lines.push(Line::from(s(
            clip_str(&format!("Feedback: {value}"), width),
            INK,
        )));
    }
    if let Some(e) = detail {
        lines.push(Line::from(s(
            clip_str(
                &format!(
                    "Last error ({} ago): {}",
                    error_age(now, e.at_unix_s),
                    e.message
                ),
                width,
            ),
            BAD,
        )));
    }
    lines
}

/// Executor CPU share of the host over the last window, peak heap of the
/// current/last turn, and the session file size.
/// Partial attribution: shared RSS and I/O waits are not assignable to a session.
fn session_resources(snap: &GatewayStatusSnapshot, tenant: &str, session: &str) -> String {
    let Some(hw) = snap.tenant_hardware.as_ref() else {
        return "-".into();
    };
    let cpu = hw.turn_cpu_window_secs.map(|_| {
        hw.session_cpu_host_shares
            .get(tenant)
            .and_then(|m| m.get(session))
            .copied()
            .unwrap_or_default()
    });
    let disk = hw
        .session_disk_bytes
        .get(tenant)
        .and_then(|m| m.get(session))
        .copied();
    let ram = hw
        .session_ram_bytes
        .get(tenant)
        .and_then(|m| m.get(session))
        .copied();
    if cpu.is_none() && ram.is_none() && disk.is_none() {
        return "-".into();
    }
    format!(
        "{} {} {}",
        cpu.map_or("-".into(), |c| format!("{:.1}%", c * 100.0)),
        ram.map_or("-".into(), short_bytes),
        disk.map_or("-".into(), short_bytes)
    )
}

fn short_bytes(n: u64) -> String {
    match n {
        0..1024 => format!("{n}B"),
        1024..1_048_576 => format!("{}K", n / 1024),
        1_048_576..1_073_741_824 => format!("{:.1}M", n as f64 / 1_048_576.0),
        _ => format!("{:.1}G", n as f64 / 1_073_741_824.0),
    }
}

fn resource_color(value: &str) -> ratatui::style::Color {
    match value
        .split_once('%')
        .and_then(|(c, _)| c.parse::<f64>().ok())
    {
        Some(c) if c >= 25.0 => BAD,
        Some(c) if c >= 5.0 => WARN,
        Some(c) if c > 0.0 => GOOD,
        _ => MUTED,
    }
}

fn error_age(now: u64, at: u64) -> String {
    let seconds = now.saturating_sub(at);
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", seconds / 60),
        3600..86400 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86400),
    }
}

#[cfg(test)]
mod model_color_tests {
    use super::*;

    #[test]
    fn latest_big_three_models_are_green() {
        for m in [
            "claude-opus-5-5",
            "gpt-6.1-sol",
            "gemini-4-neon-low",
            "openai/gpt-6.1-sol",
        ] {
            assert_eq!(model_color(m), GOOD, "{m}");
        }
        for m in [
            "claude-opus-4-8",
            "claude-sonnet-4-20250514",
            "gpt-5.6-luna",
            "gemini-3.1-pro",
        ] {
            assert_eq!(model_color(m), WARN, "{m}");
        }
        for m in ["llama3.2", "-", "sonnet"] {
            assert_eq!(model_color(m), INK, "{m}");
        }
    }
}
