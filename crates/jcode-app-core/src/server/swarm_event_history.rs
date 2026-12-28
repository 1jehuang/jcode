//! Bounded swarm event history publication.

use super::*;

pub(super) fn log_swarm_lifecycle(phase: &str, fields: Vec<(&str, String)>) {
    crate::logging::event_info(
        "SWARM_LIFECYCLE",
        Vec::from([("phase", phase.to_string())])
            .into_iter()
            .chain(fields)
            .collect::<Vec<_>>(),
    );
}

pub(in crate::server) async fn record_swarm_event(
    event_history: &Arc<RwLock<std::collections::VecDeque<SwarmEvent>>>,
    event_counter: &Arc<std::sync::atomic::AtomicU64>,
    swarm_event_tx: &broadcast::Sender<SwarmEvent>,
    session_id: String,
    session_name: Option<String>,
    swarm_id: Option<String>,
    event: SwarmEventType,
) {
    if let Some(swarm) = &swarm_id
        && matches!(&event, SwarmEventType::MemberChange { action } if action == "joined")
    {
        crate::server::swarm_mutation_state::clear_explicit_stop(swarm, &session_id);
        crate::server::swarm_mutation_state::clear_departure(swarm, &session_id);
    }
    let swarm_event = SwarmEvent {
        id: event_counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst),
        session_id,
        session_name,
        swarm_id,
        event,
        timestamp: Instant::now(),
        absolute_time: std::time::SystemTime::now(),
    };
    let _ = swarm_event_tx.send(swarm_event.clone());
    let mut history = event_history.write().await;
    let len = history.len();
    if len >= MAX_EVENT_HISTORY {
        history.pop_front();
    } else if len == history.capacity() && len > MAX_EVENT_HISTORY / 2 {
        // The final geometric growth would reserve 8192 large events for
        // a 5000-entry ring. Do not preallocate for short-lived daemons.
        history.reserve_exact(MAX_EVENT_HISTORY - len);
    }
    history.push_back(swarm_event);
}

#[tokio::test]
async fn swarm_event_history_wraps_without_doubling_the_final_allocation() {
    let history = Arc::new(RwLock::new(std::collections::VecDeque::new()));
    let counter = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (tx, _) = broadcast::channel(1);
    let count = 2 * MAX_EVENT_HISTORY + 1;
    for _ in 0..count {
        record_swarm_event(
            &history,
            &counter,
            &tx,
            String::new(),
            None,
            None,
            SwarmEventType::MemberChange {
                action: "test".into(),
            },
        )
        .await;
    }
    let history = history.read().await;
    assert_eq!(history.len(), MAX_EVENT_HISTORY);
    assert_eq!(history.capacity(), MAX_EVENT_HISTORY);
    assert!(
        history
            .iter()
            .map(|event| event.id)
            .eq((count - MAX_EVENT_HISTORY) as u64..count as u64)
    );
}

pub(in crate::server) async fn record_swarm_event_for_session(
    session_id: &str,
    event: SwarmEventType,
    swarm_members: &Arc<RwLock<HashMap<String, SwarmMember>>>,
    event_history: &Arc<RwLock<std::collections::VecDeque<SwarmEvent>>>,
    event_counter: &Arc<std::sync::atomic::AtomicU64>,
    swarm_event_tx: &broadcast::Sender<SwarmEvent>,
) {
    let (session_name, swarm_id) = {
        let members = swarm_members.read().await;
        if let Some(member) = members.get(session_id) {
            (member.friendly_name.clone(), member.swarm_id.clone())
        } else {
            (None, None)
        }
    };
    record_swarm_event(
        event_history,
        event_counter,
        swarm_event_tx,
        session_id.to_string(),
        session_name,
        swarm_id,
        event,
    )
    .await;
}
