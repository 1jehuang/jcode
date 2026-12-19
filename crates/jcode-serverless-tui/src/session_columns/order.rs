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

/// Offsets refer only to the raw vectors in this immutable Snapshot. Keep
/// prompts, errors and other long strings out of the index.
pub(crate) struct Row {
    pub(super) tenant: String,
    pub(super) session: String,
    pub(super) background: bool,
    pub(super) onboarding: bool,
    pub(super) usage: Option<usize>,
    pub(super) worker: Option<usize>,
    pub(super) turn: Option<usize>,
    clock: idle::Clock,
    state: State,
}

pub(crate) fn rows(
    snap: &GatewayStatusSnapshot,
    background: &std::collections::BTreeSet<(&str, &str)>,
) -> Vec<Row> {
    // The ordered map preserves the tenant/session tie-breaker on equal states.
    let mut states: BTreeMap<(&str, &str), Row> = BTreeMap::new();
    let mut record = |key, state: State| {
        let row = states.entry(key).or_insert_with(|| Row {
            tenant: key.0.to_owned(),
            session: key.1.to_owned(),
            background: background.contains(&key),
            onboarding: false,
            usage: None,
            worker: None,
            turn: None,
            clock: idle::Clock::default(),
            state,
        });
        row.state = row.state.min(state);
    };
    for key in live_session_keys(snap) {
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
    // Metadata annotates existing rows, but never creates a session.
    for (i, u) in snap.session_usage.iter().enumerate() {
        if let Some(row) = states.get_mut(&(u.tenant_id.as_str(), u.session_id.as_str())) {
            row.usage.get_or_insert(i);
        }
    }
    for o in &snap.onboarding {
        for id in &o.onboarding_sessions {
            if let Some(row) = states.get_mut(&(o.tenant_id.as_str(), id.as_str())) {
                row.onboarding = true;
            }
        }
    }
    for (i, worker) in snap.active_workers.iter().enumerate() {
        if let Some(row) = states.get_mut(&(worker.tenant_id.as_str(), worker.session_id.as_str()))
        {
            row.clock.observe(worker);
            if row.worker.is_none_or(|j| {
                snap.active_workers[j].connected_at_unix_s <= worker.connected_at_unix_s
            }) {
                row.worker = Some(i);
            }
        }
    }
    for (i, turn) in snap.recent_turns.iter().enumerate() {
        if let Some(row) = states.get_mut(&(turn.tenant_id.as_str(), turn.session_id.as_str()))
            && row
                .turn
                .is_none_or(|j| snap.recent_turns[j].at_unix_s <= turn.at_unix_s)
        {
            row.turn = Some(i);
        }
    }
    let mut rows: Vec<_> = states.into_values().collect();
    rows.sort_by_key(|row| (row.background, row.state));
    rows
}

impl Row {
    pub(super) fn animated(&self) -> bool {
        self.state == State::Working && !self.background
    }

    pub(crate) fn live(&self) -> bool {
        matches!(self.state, State::Working | State::Attached)
    }

    pub(super) fn status(
        &self,
        snap: &Snapshot,
        now: u64,
        width: usize,
    ) -> (String, ratatui::style::Color) {
        let age = |ts| fmt_uptime(now.saturating_sub(ts));
        let (label, color) = match self.state {
            State::Working if self.background => ("Working".into(), GOOD),
            State::Working => {
                static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
                let frames = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
                let frame = (START.get_or_init(Instant::now).elapsed().as_millis()
                    / SPINNER_TICK.as_millis())
                    % frames.len() as u128;
                (format!("{} Working", frames[frame as usize]), GOOD)
            }
            State::Attached if snap.working_sessions.is_some() || snap.active_turns == 0 => {
                (self.clock.label(snap, self.turn, now), WARN)
            }
            State::Attached => ("● Connected".into(), INPUT_TINT),
            State::Closed(Reverse(ts)) => (
                format!("Closed {} ago", age(ts)),
                closed_status_color(self.usage.map(|i| &snap.session_usage[i])),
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
    fn legacy_timer_honors_reconnect_and_truncated_history() {
        let mut snap = demo_snapshot();
        snap.working_sessions = Some(Vec::new());
        let label = |raw: &GatewayStatusSnapshot, tenant: &str, session: &str, now| {
            let snap = Snapshot::prepare(raw.clone());
            snap.rows
                .iter()
                .find(|r| r.tenant == tenant && r.session == session)
                .unwrap()
                .status(&snap, now, 100)
                .0
        };
        let w = &mut snap.active_workers[0];
        w.idle_since_unix_s = None;
        w.connected_at_unix_s = 160;
        let (t, s) = (w.tenant_id.clone(), w.session_id.clone());
        snap.recent_turns.truncate(1);
        snap.recent_turns[0].at_unix_s = 100;
        assert_eq!(label(&snap, &t, &s, 200), "● Idle for 40s");
        snap.recent_turns[0].tenant_id = "another".into();
        snap.recent_turns[0].at_unix_s = 180;
        assert_eq!(label(&snap, &t, &s, 200), "● Idle for at least 20s");
        snap.active_workers[0].idle_since_unix_s = Some(190);
        assert_eq!(label(&snap, &t, &s, 200), "● Idle for 10s");
    }

    #[test]
    fn historical_display_is_selectable_but_does_not_connect_or_duplicate_a_session() {
        let mut snap = demo_snapshot();
        let count = Snapshot::prepare(snap.clone()).rows.len();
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
        let snap = Snapshot::prepare(snap);
        assert_eq!(snap.rows.len(), count + 1);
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
        let snap = Snapshot::prepare(snap);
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
