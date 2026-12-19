//! Rendering, row details and Enter must agree, including before a first turn.
use super::*;
use std::{cmp::Reverse, collections::BTreeMap};

/// Strongest to weakest evidence. A historical display is neither a live
/// connection nor a recorded disconnect. A recent turn alone has no close time.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum State {
    Working,
    Attached,
    Closed(Reverse<u64>),
    Offline,
    Observed(Reverse<u64>),
}

pub(super) struct Row<'a> {
    pub(super) tenant: &'a str,
    pub(super) session: &'a str,
    pub(super) background: bool,
    state: State,
}

pub(super) fn rows(snap: &GatewayStatusSnapshot) -> Vec<Row<'_>> {
    let mut states = BTreeMap::new();
    let mut record = |key, state: State| {
        let current = states.entry(key).or_insert(state);
        *current = (*current).min(state);
    };
    for key in live_sessions(snap) {
        record(key, State::Attached);
    }
    for (tenant, session) in snap.working_sessions.iter().flatten() {
        record((tenant.as_str(), session.as_str()), State::Working);
    }
    for turn in &snap.recent_turns {
        record(
            (turn.tenant_id.as_str(), turn.session_id.as_str()),
            State::Offline,
        );
    }
    for closed in &snap.closed_sessions {
        record(
            (closed.tenant_id.as_str(), closed.session_id.as_str()),
            closed
                .closed_at_unix_s
                .map_or(State::Offline, |at| State::Closed(Reverse(at))),
        );
    }
    for tenant in &snap.onboarding {
        for event in &tenant.events {
            if event.kind == "client_view"
                && let Some(id) = event.session_id.as_deref().filter(|s| !s.is_empty())
            {
                record(
                    (tenant.tenant_id.as_str(), id),
                    State::Observed(Reverse(event.at_unix_s)),
                );
            }
        }
    }
    let background = transcript::background_sessions(snap);
    let mut rows: Vec<_> = states
        .into_iter()
        .map(|((tenant, session), state)| Row {
            tenant,
            session,
            state,
            background: background.contains(&(tenant, session)),
        })
        .collect();
    rows.sort_by_key(|row| (row.background, row.state));
    rows
}

impl Row<'_> {
    pub(super) fn status(
        &self,
        snap: &GatewayStatusSnapshot,
        now: u64,
        width: usize,
    ) -> (String, ratatui::style::Color) {
        let age = |ts| fmt_uptime(now.saturating_sub(ts));
        let (label, color) = match self.state {
            State::Working if self.background => ("Working".into(), GOOD),
            State::Working => {
                static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
                let frames = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
                let frame = (START.get_or_init(Instant::now).elapsed().as_millis() / 150)
                    % frames.len() as u128;
                (format!("{} Working", frames[frame as usize]), GOOD)
            }
            State::Attached if snap.working_sessions.is_some() || snap.active_turns == 0 => {
                (idle::label(snap, self.tenant, self.session, now), WARN)
            }
            State::Attached => ("● Connected".into(), INPUT_TINT),
            State::Closed(Reverse(ts)) => (
                format!("Closed {} ago", age(ts)),
                closed_status_color(
                    snap.session_usage
                        .iter()
                        .find(|u| u.tenant_id == self.tenant && u.session_id == self.session),
                ),
            ),
            State::Offline if width < 72 => ("Offline (?)".into(), BAD),
            State::Offline => ("Offline · unknown".into(), BAD),
            State::Observed(Reverse(0)) => ("Seen (?)".into(), MUTED),
            State::Observed(Reverse(ts)) => (format!("Seen {} ago", age(ts)), MUTED),
        };
        if self.background {
            (format!("BG {label}"), color)
        } else {
            (label, color)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jcode_serverless::gateway::{OnboardingEvent, SessionUsageSnapshot};

    #[test]
    fn historical_display_is_selectable_but_does_not_connect_or_duplicate_a_session() {
        let mut snap = demo_snapshot();
        let count = rows(&snap).len();
        let live = live_sessions(&snap).len();
        for (id, at) in [
            ("sess_jcode_main", 20),
            ("sess_previous", 30),
            ("idle", 40),
            ("idle", 10),
        ] {
            snap.onboarding[0].events.push(OnboardingEvent {
                session_id: Some(id.into()),
                at_unix_s: at,
                kind: "client_view".into(),
                detail: String::new(),
            });
        }
        assert_eq!(live_sessions(&snap).len(), live);
        assert_eq!(rows(&snap).len(), count + 1);
        assert_eq!(selected_session(&snap, 0).unwrap().1, "sess_jcode_main");
        assert_eq!(
            selected_session(&snap, count),
            Some(("jeremy".into(), "idle".into()))
        );
        let lines = session_lines(&snap, 170, 30, count, true, 50);
        assert!(lines.last().unwrap().to_string().contains("Seen 10s ago"));
        assert!(lines.iter().any(|l| l.to_string().contains("Closed")));
    }

    #[test]
    fn real_chat_precedes_busy_background_jobs_and_row_metadata_is_tenant_scoped() {
        const WORKER: &str = "sess_36d9194d-afa5-418a-be7d-37527c27aa59";
        let mut snap = demo_snapshot();
        let working = snap.working_sessions.as_mut().unwrap();
        working.push(("a".into(), WORKER.into()));
        working.push(("z".into(), WORKER.into()));
        snap.session_usage.push(SessionUsageSnapshot {
            tenant_id: "a".into(),
            session_id: WORKER.into(),
            prompt_count: Some(1),
            last_prompt: Some("**User:** <system-reminder> # Session Context Date: private".into()),
            ..Default::default()
        });
        assert_eq!(selected_session(&snap, 0).unwrap().1, "sess_jcode_main");
        assert_eq!(
            selected_session(&snap, 1),
            Some(("z".into(), WORKER.into()))
        );
        assert_eq!(
            selected_session(&snap, usize::MAX),
            Some(("a".into(), WORKER.into()))
        );
        for width in [65, 160, 280] {
            let lines = session_lines(&snap, width, 30, usize::MAX, true, now_unix_s());
            let last = lines.last().unwrap().to_string();
            assert!(last.contains("BG Working"), "{last}");
            assert!(!last.contains("**User") && !last.contains("1>") && !last.contains("private"));
            assert!(last.width() <= width);
        }
    }
}
