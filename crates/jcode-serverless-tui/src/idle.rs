use super::{GatewayStatusSnapshot, fmt_uptime};

pub(super) fn label(snap: &GatewayStatusSnapshot, tenant: &str, session: &str, now: u64) -> String {
    let workers = snap
        .active_workers
        .iter()
        .filter(|w| w.tenant_id == tenant && w.session_id == session);
    let (mut clock, mut attached) = (None, None);
    for w in workers {
        clock = clock.max(w.idle_since_unix_s);
        attached =
            Some(attached.map_or(w.connected_at_unix_s, |t: u64| t.min(w.connected_at_unix_s)));
    }
    if let Some(t) = clock {
        return format!("● Idle for {}", fmt_uptime(now.saturating_sub(t)));
    }
    let last = snap
        .recent_turns
        .iter()
        .filter(|t| t.tenant_id == tenant && t.session_id == session)
        .map(|t| t.at_unix_s)
        .max();
    let Some(mut since) = last.max(attached) else {
        return "● Idle".into();
    };
    // Legacy gateways may have evicted a more recent completion from their rolling history.
    let mut qualifier = "";
    if last.is_none() && snap.total_turns > snap.recent_turns.len() as u64 {
        let Some(oldest) = snap.recent_turns.iter().map(|t| t.at_unix_s).min() else {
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_timer_honors_reconnect_and_truncated_history() {
        let mut snap = crate::demo_snapshot();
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
}
