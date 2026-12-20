use super::{Snapshot, WorkerSnapshot, fmt_uptime};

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

    pub fn label(&self, snap: &Snapshot, turn: Option<usize>, now: u64) -> String {
        if let Some(t) = self.idle_since {
            return format!("● Idle for {}", fmt_uptime(now.saturating_sub(t)));
        }
        let last = turn.map(|i| snap.recent_turns[i].at_unix_s);
        let Some(mut since) = last.max(self.attached) else {
            return "● Idle".into();
        };
        // Legacy gateways may have evicted a more recent completion from their rolling history.
        let mut qualifier = "";
        if last.is_none() && snap.total_turns > snap.recent_turns.len() as u64 {
            let Some(oldest) = snap.oldest_turn else {
                return "● Idle".into();
            };
            if since < oldest {
                since = oldest;
                qualifier = "at least ";
            }
        }
        format!(
            "● Idle for {qualifier}{}",
            fmt_uptime(now.saturating_sub(since))
        )
    }
}
