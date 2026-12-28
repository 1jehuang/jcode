//! Shared labels for Sessions and the explicit operator CLI. Nothing is
//! resolved by elapsed time, status code, message matching or a later success.
use super::*;
use anyhow::ensure;
use jcode_serverless::gateway::{SessionErrorSnapshot, SessionUsageSnapshot};
use ratatui::style::Color;
use serde_json::json;
mod attribution;
mod panel;
pub(crate) use attribution::Attribution;
pub(super) use panel::{Editor, render};
pub(super) const TAB: usize = 7;

fn occurrence(
    rows: &[SessionUsageSnapshot],
    index: usize,
) -> Option<(&SessionUsageSnapshot, &SessionErrorSnapshot)> {
    let row = rows.get(index)?;
    Some((row, row.last_error.as_ref()?))
}

/// False when the selected occurrence disappeared. Do not implicitly arm
/// the unrelated replacement for a replay or operator edit.
pub(super) fn follow(before: &Snapshot, after: &Snapshot, cursor: &mut usize) -> bool {
    let Some(&i) = before.errors.get(*cursor) else {
        return true;
    };
    let Some((_, error)) = occurrence(&before.session_usage, i) else {
        return false;
    };
    let id = &error.occurrence_id;
    if !id.is_empty()
        && let Some(index) = after.errors.iter().position(|&j| {
            occurrence(&after.session_usage, j).is_some_and(|(_, e)| e.occurrence_id == *id)
        })
    {
        *cursor = index;
        return true;
    }
    id.is_empty()
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(super) enum State {
    Open,
    Resolved,
    Cancelled,
    Untracked,
}

impl State {
    pub(super) fn of(error: &SessionErrorSnapshot) -> Self {
        if error.resolution.is_some() {
            Self::Resolved
        } else if error.message == "409: turn explicitly cancelled" {
            Self::Cancelled
        } else if error.occurrence_id.is_empty() {
            Self::Untracked
        } else {
            Self::Open
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Resolved => "Resolved",
            Self::Cancelled => "Cancelled",
            Self::Untracked => "Untracked",
        }
    }
}

/// Keep attribution independent from the lifecycle used for counts, CLI
/// filtering and operator actions. The Errors list also names the color cue.
fn badge(error: &SessionErrorSnapshot) -> (&'static str, Color) {
    let state = State::of(error);
    match state {
        State::Open => {
            let attribution = Attribution::of(&error.message);
            let text = match attribution {
                Attribution::Jcode => "Open · Jcode",
                Attribution::Unclear => "Open · Unclear",
                Attribution::External => "Open · External",
            };
            (text, attribution.color())
        }
        State::Resolved => (state.label(), GOOD),
        State::Cancelled => (state.label(), MUTED),
        State::Untracked => (state.label(), WARN),
    }
}

pub(super) fn color(error: &SessionErrorSnapshot) -> Color {
    badge(error).1
}

pub(super) fn cell(error: &SessionErrorSnapshot, now: u64, width: usize) -> String {
    use attribution::Preview;
    use unicode_width::UnicodeWidthStr;

    let age = session_columns::short_age(now, error.at_unix_s);
    let state = State::of(error);
    if state == State::Cancelled {
        return format!("Stop {age}");
    }
    let (_, preview) = Attribution::classify(&error.message);
    let earlier = error.later_reply && matches!(state, State::Open | State::Untracked);
    let prefix = if width >= 24 {
        let ago = if preview.is_some() { "" } else { " ago" };
        let label = if earlier { "Earlier" } else { state.label() };
        format!("{label} {age}{ago}")
    } else if earlier {
        format!("~{age}")
    } else {
        let symbol = match state {
            State::Open => "!",
            State::Resolved => "✓",
            State::Untracked => "?",
            State::Cancelled => unreachable!(),
        };
        format!("{symbol}{age}")
    };
    let Some((code, preview)) = preview else {
        return format!("{prefix} {}", error.message);
    };

    // Common layouts leave just 3–8 cells after state, age and HTTP code.
    // Fit a whole cause and its safety cue rather than clipping off the cue.
    let prefix = format!("{prefix} {code}:");
    let room = width.saturating_sub(prefix.width());
    let (labels, suffixes): (_, &[&str]) = match preview {
        Preview::Unknown(labels) => (labels, &[" · unknown/no replay", "? no replay", "?"]),
        Preview::Committed(labels) => (labels, &[" · no replay", "×"]),
        Preview::Known(labels) => (labels, &[""]),
    };
    for label in labels {
        for suffix in suffixes {
            let needed = label.width() + suffix.width();
            if needed <= room {
                let gap = if needed < room { " " } else { "" };
                return format!("{prefix}{gap}{label}{suffix}");
            }
        }
    }
    format!("{prefix}{}", suffixes.last().copied().unwrap_or("?"))
}

fn short_id(error: &SessionErrorSnapshot) -> &str {
    error.occurrence_id.get(..12).unwrap_or("-")
}

pub(super) fn detail(error: &SessionErrorSnapshot, now: u64, width: usize) -> Line<'static> {
    let state = State::of(error);
    let age = session_columns::short_age(now, error.at_unix_s);
    let label = state.label();
    let id = short_id(error);
    let context = if error.later_reply {
        " · later reply"
    } else {
        ""
    };
    let text = if let Some(fixed) = &error.resolution {
        let since = session_columns::short_age(now, fixed.at_unix_s);
        format!(
            "{label} {since} ago{context} · {id} · {} · {age} ago: {}",
            fixed.fix, error.message
        )
    } else {
        format!("{label}{context} · {id} · {age} ago: {}", error.message)
    };
    Line::from(s(clip_str(&text, width), color(error)))
}

const COMMANDS: [&str; 4] = [
    "--errors",
    "--open-errors",
    "--resolve-error",
    "--reopen-error",
];

pub(super) fn requested(args: &[String]) -> bool {
    args.iter()
        .any(|arg| COMMANDS.contains(&arg.as_str()) || arg == "--fix")
}

fn utc(at: u64) -> String {
    let Ok(seconds) = i64::try_from(at) else {
        return "-".into();
    };
    chrono::DateTime::from_timestamp(seconds, 0)
        .map_or_else(|| "-".into(), |t| t.format("%F %T").to_string())
}

pub(super) fn newest(snap: &GatewayStatusSnapshot) -> Vec<usize> {
    let mut errors: Vec<_> = snap
        .session_usage
        .iter()
        .enumerate()
        .filter_map(|(i, row)| row.last_error.as_ref().map(|_| i))
        .collect();
    errors.sort_by_key(|&i| {
        std::cmp::Reverse(
            snap.session_usage[i]
                .last_error
                .as_ref()
                .map(|e| e.at_unix_s),
        )
    });
    errors
}

fn report(snap: &GatewayStatusSnapshot, open_only: bool) -> String {
    let mut out = String::from("LAST ERROR (UTC)     OCCURRENCE   STATUS     REASON / FIX\n");
    for i in newest(snap) {
        let Some((_, e)) = occurrence(&snap.session_usage, i) else {
            continue;
        };
        let state = State::of(e);
        if open_only && matches!(state, State::Resolved | State::Cancelled) {
            continue;
        }
        let mut text = e.message.clone();
        if e.later_reply {
            text.push_str(" · later reply recorded");
        }
        if let Some(r) = &e.resolution {
            text.push_str(&format!(" · {} UTC: {}", utc(r.at_unix_s), r.fix));
        }
        let clean: String = jcode_provider_metadata::redact_key_tokens(&text)
            .chars()
            .filter(|c| !c.is_control())
            .collect();
        out.push_str(&format!(
            "{} {:12} {:10} {clean}\n",
            utc(e.at_unix_s),
            short_id(e),
            state.label()
        ));
    }
    out
}

fn select<'a>(
    snap: &'a GatewayStatusSnapshot,
    id: &str,
) -> Result<(&'a SessionUsageSnapshot, &'a SessionErrorSnapshot)> {
    ensure!(
        (12..=32).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "use the occurrence ID from --errors"
    );
    let mut matching = snap.session_usage.iter().filter_map(|row| {
        let error = row.last_error.as_ref()?;
        error.occurrence_id.starts_with(id).then_some((row, error))
    });
    let entry = matching
        .next()
        .context("occurrence no longer current, check --errors")?;
    ensure!(
        matching.next().is_none(),
        "ambiguous ID, use a longer occurrence ID"
    );
    Ok(entry)
}

fn endpoint(base: &str) -> Result<String> {
    let url = if base.contains("://") {
        base.to_owned()
    } else {
        format!("http://{base}")
    };
    let uri = url.parse::<ureq::http::Uri>()?;
    ensure!(
        uri.host().is_some()
            && uri.query().is_none()
            && !url.contains('@')
            && (url.starts_with("https://")
                || (url.starts_with("http://")
                    && matches!(uri.host(), Some("127.0.0.1" | "[::1]" | "localhost")))),
        "error administration requires HTTPS or loopback"
    );
    Ok(url)
}

fn parse(args: &[String]) -> Result<Vec<&str>> {
    // Reject mixed modes and missing/duplicate flags before any network I/O.
    let mut cmd = Vec::new();
    let mut iter = args.iter().map(String::as_str);
    while let Some(arg) = iter.next() {
        match arg {
            "--gateway" | "--admin-token" => {
                ensure!(
                    args.iter().filter(|a| *a == arg).count() == 1,
                    "duplicate {arg}"
                );
                ensure!(
                    iter.next().is_some_and(|v| !v.starts_with("--")),
                    "missing {arg} value"
                );
            }
            "--demo" => (),
            "--fix" | "--resolve-error" | "--reopen-error" => {
                let value = iter
                    .next()
                    .filter(|v| !v.trim_start().starts_with('-') && !v.trim().is_empty())
                    .with_context(|| format!("missing {arg} value"))?;
                cmd.extend([arg, value]);
            }
            _ => cmd.push(arg),
        }
    }
    Ok(cmd)
}

pub(super) fn run(args: &[String], gateway: &str, token: Option<&str>, demo: bool) -> Result<()> {
    let cmd = parse(args)?;
    let change = match cmd.as_slice() {
        ["--errors" | "--open-errors"] => None,
        ["--resolve-error", id, "--fix", fix] => Some((*id, Some(*fix))),
        ["--reopen-error", id] => Some((*id, None)),
        _ => anyhow::bail!(
            "use --errors, --open-errors, --resolve-error ID --fix NOTE or --reopen-error ID"
        ),
    };
    ensure!(!demo || change.is_none(), "demo is read-only");
    let url = endpoint(gateway)?;
    let snap = if demo {
        demo_snapshot()
    } else {
        ensure!(
            token.is_some_and(|t| !t.trim().is_empty()),
            "admin token required"
        );
        admin::fetch_status(&url, token, &mut Vec::new())
            .context("could not read gateway status, no update sent")?
    };
    let Some((id, fix)) = change else {
        print!("{}", report(&snap, cmd[0] == "--open-errors"));
        return Ok(());
    };
    let (row, e) = select(&snap, id)?;
    let saved = save(
        &url,
        token.context("admin token required")?,
        &row.tenant_id,
        &row.session_id,
        e,
        fix,
    )?;
    println!("{saved}");
    Ok(())
}

fn save(
    url: &str,
    token: &str,
    tenant_id: &str,
    session_id: &str,
    e: &SessionErrorSnapshot,
    fix: Option<&str>,
) -> Result<String> {
    let note = fix.map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "));
    let fix = note.as_deref();
    let action = match fix {
        Some(fix) => {
            ensure!(
                State::of(e) == State::Open,
                "only open errors can be resolved"
            );
            ensure!(
                !fix.is_empty() && fix.len() <= 160,
                "enter a fix of at most 160 bytes"
            );
            json!({"resolve":fix})
        }
        None => json!({"reopen": e.resolution.as_ref().context("not resolved")?}),
    };
    let update = json!({"tenant_id":tenant_id,"session_id":session_id,"occurrence_id":e.occurrence_id,"action":action});
    admin::update_resolution(url, token, &update)?;
    let after = admin::fetch_status(url, Some(token), &mut Vec::new())
        .context("update acknowledged, verify with --errors")?;
    let (_, saved) = select(&after, &e.occurrence_id)?;
    ensure!(
        saved.resolution.as_ref().map(|r| r.fix.as_str()) == fix,
        "update not visible, verify with --errors"
    );
    Ok(format!("{} {}", State::of(saved).label(), short_id(saved)))
}

#[cfg(test)]
mod tests;
