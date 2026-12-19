//! Runtime tab 5: per-person onboarding timelines reported by the gateway.
use crate::widgets::*;
use jcode_serverless::gateway::{GatewayStatusSnapshot, OnboardingEvent, TenantOnboardingSnapshot};
use ratatui::text::Line;

const MAX_EVENTS_PER_PERSON: usize = 8;

pub(crate) fn presentation<'a>(
    tenant: &str,
    event: &'a OnboardingEvent,
    background: &std::collections::BTreeSet<(&str, &str)>,
) -> (String, &'a str) {
    if event.kind == "client_view" {
        return ("display".into(), "Client display reported");
    }
    let kind = event.kind.replace('_', " ");
    if event
        .session_id
        .as_deref()
        .is_some_and(|id| background.contains(&(tenant, id)))
    {
        if event.kind == "submitted" {
            return ("Background".into(), "Memory extraction");
        }
        return (format!("BG {kind}"), &event.detail);
    }
    (kind, &event.detail)
}

fn state_rank(o: &TenantOnboardingSnapshot) -> u8 {
    match o.state.as_str() {
        "stuck" => 0,
        "not_started" => 1,
        _ => 2,
    }
}

fn last_activity(o: &TenantOnboardingSnapshot) -> u64 {
    o.events.iter().map(|e| e.at_unix_s).max().unwrap_or(0)
}

fn event_color(kind: &str) -> ratatui::style::Color {
    match kind {
        "completed" => GOOD,
        "failed" | "no_reply" | "vault_import_failed" | "rejected" => BAD,
        "grant" => ACCENT,
        _ => INK,
    }
}

pub(crate) fn onboarding_lines(
    snap: &GatewayStatusSnapshot,
    now: u64,
    width: usize,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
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
    // Only people whose onboarding is in progress or was observed by the
    // ledger. Long-standing users with nothing recorded are omitted.
    let mut people: Vec<&TenantOnboardingSnapshot> = snap
        .onboarding
        .iter()
        .filter(|o| o.state != "completed" || !o.events.is_empty())
        .collect();
    people.sort_by_key(|o| (state_rank(o), std::cmp::Reverse(last_activity(o))));
    let count = |state: &str| snap.onboarding.iter().filter(|o| o.state == state).count();
    lines.push(fit_line(
        vec![
            bold("Onboarding  ", INK),
            s(format!("{} stuck", count("stuck")), BAD),
            s("  ·  ", MUTED),
            s(
                format!("{} logged in, no prompt", count("not_started")),
                WARN,
            ),
            s("  ·  ", MUTED),
            s(format!("{} reached a reply", count("completed")), GOOD),
            s("   ◆ marks onboarding rows in Sessions", MUTED),
        ],
        width,
    ));
    let background = crate::transcript::background_sessions(snap);
    for o in people {
        let email = crate::tenant_email(snap, &o.tenant_id).to_owned();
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
                    &o.tenant_id[..o.tenant_id.len().min(8)],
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
        lines.push(fit_line(head, width));
        let skip = o.events.len().saturating_sub(MAX_EVENTS_PER_PERSON);
        if skip > 0 {
            lines.push(fit_line(
                vec![s(format!("    … {skip} earlier events"), MUTED)],
                width,
            ));
        }
        for e in &o.events[skip..] {
            let (kind, detail) = presentation(&o.tenant_id, e, &background);
            let ago = if e.at_unix_s == 0 {
                "?".into()
            } else {
                fmt_uptime(now.saturating_sub(e.at_unix_s))
            };
            let session = e
                .session_id
                .as_deref()
                .map(|id| format!("{} ", &id[..id.len().min(8)]))
                .unwrap_or_default();
            lines.push(fit_line(
                vec![
                    s(format!("    {ago:>7} ago  "), MUTED),
                    s(format!("{kind:<10} "), event_color(&e.kind)),
                    s(session, FAINT),
                    s(detail.to_owned(), INK),
                ],
                width,
            ));
        }
    }
    lines
}
