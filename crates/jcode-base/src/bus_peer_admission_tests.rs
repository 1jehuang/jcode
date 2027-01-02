//! Peer backlog limits apply before the runtime consumer can read or dispatch.
use super::*;

fn publish(bus: &Bus, owner: &str, content: String) {
    bus.publish(BusEvent::PeerMessageReceived(PeerMessageReceived {
        session_id: owner.into(),
        notification: content,
    }));
}
fn drain(
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<RuntimeBusDelivery>,
) -> Vec<RuntimeBusDelivery> {
    let mut result = Vec::new();
    while let Ok(event) = receiver.try_recv() {
        result.push(event);
    }
    result
}

#[test]
fn peer_backlog_is_bounded_before_receipt_and_keeps_other_runtime_work() {
    let bus = Bus::new_isolated_for_tests();
    let mut receiver = bus.subscribe_runtime();
    let mut observers = bus.subscribe();
    for index in 0..16 {
        publish(&bus, "budget-count", format!("admitted-{index}"));
    }
    publish(&bus, "budget-count", "rejected-newest".into());
    publish(&bus, "other-owner", "other session is admitted".into());
    bus.publish(super::tests::completion());
    let mut held = drain(&mut receiver);
    assert_eq!(
        held.len(),
        18,
        "only the first 16 peers, another owner and a completion belong in the queue"
    );
    for (index, event) in held.iter().take(16).enumerate() {
        assert!(
            matches!(&event.event,BusEvent::PeerMessageReceived(peer) if peer.notification == format!("admitted-{index}"))
        );
    }
    assert!(
        matches!(&held[16].event,BusEvent::PeerMessageReceived(peer) if peer.session_id == "other-owner")
    );
    assert!(matches!(&held[17].event, BusEvent::SwarmAwaitCompleted(_)));
    let mut observed = 0;
    while let Ok(event) = observers.try_recv() {
        assert!(
            !matches!(&event,BusEvent::PeerMessageReceived(peer) if peer.notification == "rejected-newest")
        );
        observed += 1;
    }
    assert_eq!(observed, 18);
    // Receipt is not completion; a cloned delivery still owns its reservation.
    let clone = held[0].clone();
    drop(held.remove(0));
    publish(&bus, "budget-count", "still-full".into());
    assert!(receiver.try_recv().is_err());
    drop(clone);
    publish(&bus, "budget-count", "capacity-restored".into());
    assert!(
        matches!(receiver.try_recv().unwrap().event,BusEvent::PeerMessageReceived(peer) if peer.notification == "capacity-restored")
    );
    drop(held);
    assert!(bus.runtime_delivery_checkpoint().is_some());
}

#[test]
fn peer_backlog_has_per_owner_and_global_payload_limits() {
    let bus = Bus::new_isolated_for_tests();
    let mut receiver = bus.subscribe_runtime();
    publish(&bus, "budget-bytes", "x".repeat(768 * 1024));
    publish(&bus, "budget-bytes", "y".repeat(768 * 1024));
    let held = drain(&mut receiver);
    assert_eq!(held.len(), 1, "one owner's payloads must stay under 1 MiB");
    drop(held);
    for index in 0..12 {
        publish(
            &bus,
            &format!("global-bytes-{index}"),
            "x".repeat(768 * 1024),
        );
    }
    bus.publish(super::tests::completion());
    let held = drain(&mut receiver);
    assert_eq!(
        held.len(),
        11,
        "ten payloads fit under 8 MiB; the completion remains admissible"
    );
    assert!(matches!(&held[10].event, BusEvent::SwarmAwaitCompleted(_)));
    drop(held);
    assert!(bus.runtime_delivery_checkpoint().is_some());
    publish(&bus, "budget-bytes", "after release".into());
    assert!(receiver.try_recv().is_ok());
}

#[test]
fn peer_backlog_global_count_recovers_when_a_receiver_closes() {
    let bus = Bus::new_isolated_for_tests();
    let mut receiver = bus.subscribe_runtime();
    for index in 0..300 {
        publish(&bus, &format!("global-count-{index}"), "bounded".into());
    }
    let held = drain(&mut receiver);
    assert_eq!(
        held.len(),
        256,
        "many owners must share a global backlog limit"
    );
    drop(held);
    publish(&bus, "receiver-closure", "held in receiver".into());
    drop(receiver);
    assert!(bus.runtime_delivery_checkpoint().is_some());
    let mut next = bus.subscribe_runtime();
    publish(&bus, "receiver-closure", "new receiver is admitted".into());
    assert!(next.try_recv().is_ok());
}

#[test]
fn peer_backlog_counts_every_subscriber_and_releases_owner_entries() {
    let bus = Bus::new_isolated_for_tests();
    let mut first = bus.subscribe_runtime();
    let second = bus.subscribe_runtime();
    for index in 0..10 {
        publish(&bus, "shared-owner", format!("message-{index}"));
    }
    let held = drain(&mut first);
    assert_eq!(held.len(), 8, "two retained copies consume each admission");
    {
        let budget = bus.runtime_peers.lock().unwrap();
        assert_eq!(budget.messages, 16);
        assert_eq!(budget.sessions.len(), 1);
        assert_eq!(budget.sessions["shared-owner"].0, 16);
    }
    drop(held);
    assert_eq!(bus.runtime_peers.lock().unwrap().messages, 8);
    drop(second);
    {
        let budget = bus.runtime_peers.lock().unwrap();
        assert_eq!((budget.messages, budget.bytes), (0, 0));
        assert!(
            budget.sessions.is_empty(),
            "closed receivers release owner metadata"
        );
    }
    let mut second = bus.subscribe_runtime();
    publish(&bus, "shared-bytes", "too large per copy".repeat(40 * 1024));
    assert!(first.try_recv().is_err());
    assert!(second.try_recv().is_err());
    publish(&bus, "shared-bytes", "x".repeat(400 * 1024));
    assert!(first.try_recv().is_ok());
    assert!(second.try_recv().is_ok());
    let budget = bus.runtime_peers.lock().unwrap();
    assert_eq!((budget.messages, budget.bytes), (0, 0));
    assert!(budget.sessions.is_empty());
    assert!(bus.runtime_delivery_checkpoint().is_some());
}
