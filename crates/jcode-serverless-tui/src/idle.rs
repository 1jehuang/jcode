use super::{Snapshot, WorkerSnapshot, fmt_uptime, session_columns::short_age};
use unicode_width::UnicodeWidthStr;

#[derive(Default)]
pub(super) struct Clock {
    idle_since: Option<u64>,
    attached: Option<u64>,
}

impl Clock {
    pub fn observe(&mut self, worker: &WorkerSnapshot) {
        self.idle_since = self.idle_since.max(worker.idle_since_unix_s);
        let at = worker.connected_at_unix_s;
        self.attached = Some(self.attached.map_or(at, |prev| prev.min(at)));
    }

    pub fn label(&self, snap: &Snapshot, turn: Option<usize>, now: u64, width: usize) -> String {
        let label = |since, lower_bound| {
            let (long, short) = if lower_bound {
                ("● Idle for at least ", "Idle ≥")
            } else {
                ("● Idle for ", "● Idle ")
            };
            if width > long.width() {
                let age = fmt_uptime(now.saturating_sub(since));
                let prefix = if long.width() + age.len() <= width {
                    long
                } else {
                    short
                };
                if prefix.width() + age.len() <= width {
                    return format!("{prefix}{age}");
                }
            }
            format!("{short}{}", short_age(now, since))
        };
        if let Some(t) = self.idle_since {
            return label(t, false);
        }
        let last = turn.map(|i| snap.recent_turns[i].at_unix_s);
        let Some(since) = last.max(self.attached) else {
            return "● Idle".into();
        };
        // Legacy gateways may have evicted a more recent completion from their rolling history.
        if last.is_none() && snap.total_turns > snap.recent_turns.len() as u64 {
            let Some(oldest) = snap.oldest_turn else {
                return "● Idle".into();
            };
            if since < oldest {
                return label(oldest, true);
            }
        }
        label(since, false)
    }
}
