//! Runtime tab 5: per-person onboarding timelines reported by the gateway.
use crate::Snapshot;
use crate::widgets::*;
use jcode_serverless::gateway::OnboardingEvent;
use ratatui::text::Line;

const MAX_EVENTS_PER_PERSON: usize = 8;

pub(crate) fn presentation<'a>(
    tenant: &str,
    event: &'a OnboardingEvent,
    snap: &Snapshot,
) -> (String, &'a str) {
    if event.kind == "client_view" {
        return ("display".into(), "Client display reported");
    }
    let kind = event.kind.replace('_', " ");
    if event
        .session_id
        .as_deref()
        .is_some_and(|id| snap.is_background(tenant, id))
    {
        if event.kind == "submitted" {
            return ("Background".into(), "Memory extraction");
        }
        return (format!("BG {kind}"), &event.detail);
    }
    (kind, &event.detail)
}

pub(crate) fn event_color(event: &OnboardingEvent) -> ratatui::style::Color {
    match event.kind.as_str() {
        "completed" => GOOD,
        "failed" | "rejected" => crate::errors::Attribution::of(&event.detail).color(),
        "no_reply" | "vault_import_failed" => BAD,
        "grant" => ACCENT,
        _ => INK,
    }
}

pub(crate) fn onboarding_lines(
    snap: &Snapshot,
    now: u64,
    width: usize,
    height: usize,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if height == 0 {
        return lines;
    }
    if snap.onboarding.is_empty() {
        lines.push(fit_line(
            vec![s(
                "Gateway reports no onboarding data (older gateway?).",
                MUTED,
            )],
            width,
        ));
        return lines;
    }
    lines.push(fit_line(
        vec![
            bold("Onboarding  ", INK),
            s(format!("{} stuck", snap.stuck), BAD),
            s("  ·  ", MUTED),
            s(format!("{} logged in, no prompt", snap.not_started), WARN),
            s("  ·  ", MUTED),
            s(format!("{} reached a reply", snap.completed), GOOD),
            s("   ◆ marks onboarding rows in Sessions", MUTED),
        ],
        width,
    ));
    for &index in &snap.people[0] {
        if lines.len() >= height {
            break;
        }
        let o = &snap.onboarding[index];
        let email = snap.email(&o.tenant_id);
        let (label, color) = match o.state.as_str() {
            "stuck" => ("STUCK", BAD),
            "not_started" => ("NO PROMPT", WARN),
            _ => ("DONE", GOOD),
        };
        let mut head = vec![
            s(format!("{label:<9} "), color),
            bold(email, INK),
            s(
                format!(
                    "  {} · {} sessions, {} answered",
                    clip_str(&o.tenant_id, 8),
                    o.submitted_sessions,
                    o.completed_sessions
                ),
                MUTED,
            ),
        ];
        if let (Some(first), Some(start)) = (
            o.first_completed_turn_unix_s,
            o.events.first().map(|e| e.at_unix_s),
        ) {
            head.push(s(
                format!(
                    " · first reply after {}",
                    fmt_uptime(first.saturating_sub(start))
                ),
                GOOD,
            ));
        }
        if o.reconstructed {
            head.push(s(" · from checkpoints", MUTED));
        }
        lines.push(Line::from(""));
        if lines.len() >= height {
            break;
        }
        lines.push(fit_line(head, width));
        let skip = o.events.len().saturating_sub(MAX_EVENTS_PER_PERSON);
        if skip > 0 && lines.len() < height {
            lines.push(fit_line(
                vec![s(format!("    … {skip} earlier events"), MUTED)],
                width,
            ));
        }
        for e in o.events[skip..]
            .iter()
            .take(height.saturating_sub(lines.len()))
        {
            let (kind, detail) = presentation(&o.tenant_id, e, snap);
            let ago = if e.at_unix_s == 0 {
                "?".into()
            } else {
                fmt_uptime(now.saturating_sub(e.at_unix_s))
            };
            let session = e
                .session_id
                .as_deref()
                .map(|id| format!("{} ", clip_str(id, 8)))
                .unwrap_or_default();
            lines.push(fit_line(
                vec![
                    s(format!("    {ago:>7} ago  "), MUTED),
                    s(format!("{kind:<10} "), event_color(e)),
                    s(session, FAINT),
                    s(detail.to_owned(), INK),
                ],
                width,
            ));
        }
    }
    lines
}
