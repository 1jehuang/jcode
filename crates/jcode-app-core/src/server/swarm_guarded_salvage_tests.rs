use super::super::salvage_assignments_of_dead_member;
use super::owner_notifications::running_plan_assigned_to;
use super::swarm_member;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::RwLock;

#[tokio::test]
async fn guarded_salvage_skips_recovered_member() {
    // A worker that recovered after the sweep applied its failed status
    // must keep its assignments: the guard re-checks the dead state under
    // the plans write lock, and a rejection leaves the plan untouched so a
    // second worker cannot receive the same task while it still runs.
    let swarm_members = Arc::new(RwLock::new(HashMap::new()));
    let swarms_by_id = Arc::new(RwLock::new(HashMap::from([(
        "swarm-1".to_string(),
        HashSet::from(["worker".to_string()]),
    )])));
    let swarm_coordinators = Arc::new(RwLock::new(HashMap::new()));
    let swarm_plans = running_plan_assigned_to("worker", None);
    {
        let mut members = swarm_members.write().await;
        members.insert(
            "worker".to_string(),
            swarm_member("worker", "agent", true).0,
        );
    }

    // The sweep applied ("failed", detail); the member is `ready` now, so the
    // guarded salvage must leave the plan untouched.
    let outcome = salvage_assignments_of_dead_member(
        "worker",
        "swarm-1",
        &swarm_members,
        &swarms_by_id,
        &swarm_plans,
        &swarm_coordinators,
        Some(("failed", "spawned client never subscribed")),
    )
    .await;

    assert!(outcome.requeued_task_ids.is_empty());
    assert!(outcome.failed_task_ids.is_empty());
    let plans = swarm_plans.read().await;
    let plan = plans.get("swarm-1").expect("plan");
    assert_eq!(plan.items[0].status, "running");
    assert_eq!(plan.items[0].assigned_to.as_deref(), Some("worker"));
}

#[tokio::test]
async fn guarded_salvage_requeues_still_dead_member() {
    // With the member still in the dead state, the guarded salvage behaves
    // exactly like the plain one.
    let swarm_members = Arc::new(RwLock::new(HashMap::new()));
    let swarms_by_id = Arc::new(RwLock::new(HashMap::from([(
        "swarm-1".to_string(),
        HashSet::from(["worker".to_string()]),
    )])));
    let swarm_coordinators = Arc::new(RwLock::new(HashMap::new()));
    let swarm_plans = running_plan_assigned_to("worker", None);
    {
        let mut members = swarm_members.write().await;
        let (mut worker, _rx) = swarm_member("worker", "agent", true);
        worker.status = "failed".to_string();
        worker.detail = Some("crashed".to_string());
        members.insert("worker".to_string(), worker);
    }

    // The member still carries the dead state the sweep applied, so the
    // guarded salvage requeues exactly like the unguarded path.
    let outcome = salvage_assignments_of_dead_member(
        "worker",
        "swarm-1",
        &swarm_members,
        &swarms_by_id,
        &swarm_plans,
        &swarm_coordinators,
        Some(("failed", "crashed")),
    )
    .await;

    assert_eq!(outcome.requeued_task_ids, vec!["task-1".to_string()]);
    let plans = swarm_plans.read().await;
    let plan = plans.get("swarm-1").expect("plan");
    assert_eq!(plan.items[0].status, "queued");
    assert_eq!(plan.items[0].assigned_to, None);
}

#[tokio::test]
async fn guarded_salvage_does_not_deadlock_against_assignment_and_member_writer() {
    // Lock-order regression (greptile PRRT_kwDOQz8JRs7KIdiz): the salvage
    // used to take the plans write lock and then the members read lock, while
    // `resolve_assignment_target_session` (called by the same event loop's
    // task-assignment path) holds the members read lock while awaiting the
    // plans read lock. With a member writer queued in between, tokio's
    // write-preferring RwLock made the salvage wait behind the writer, the
    // writer wait on the assignment's held read guard, and the assignment
    // wait on the plans lock the salvage held: a permanent three-way freeze.
    // The salvage now takes the members read guard FIRST and holds it through
    // the plans write lock, so both paths use the same members-before-plans
    // order. This test reproduces the interleaving with a real assignment
    // resolution and a queued member writer; the old order hangs (the test
    // would time out on a single-threaded runtime), the new order completes.
    let swarm_members = Arc::new(RwLock::new(HashMap::new()));
    let swarms_by_id = Arc::new(RwLock::new(HashMap::from([(
        "swarm-1".to_string(),
        HashSet::from(["worker".to_string()]),
    )])));
    let swarm_coordinators = Arc::new(RwLock::new(HashMap::new()));
    let swarm_plans = running_plan_assigned_to("worker", None);
    {
        let mut members = swarm_members.write().await;
        let (mut worker, _rx) = swarm_member("worker", "agent", true);
        worker.status = "failed".to_string();
        worker.detail = Some("crashed".to_string());
        members.insert("worker".to_string(), worker);
    }

    // Hold the members read lock exactly like the assignment path does:
    // `resolve_assignment_target_session` keeps its members guard while it
    // awaits the plans lock. The sleep widens the window so the queued writer
    // and the salvage settle into their lock queues before the plans read.
    let assignment_members = Arc::clone(&swarm_members);
    let assignment_plans = Arc::clone(&swarm_plans);
    let assignment = tokio::spawn(async move {
        let members = assignment_members.read().await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let plans = assignment_plans.read().await;
        (
            members.contains_key("worker"),
            plans.contains_key("swarm-1"),
        )
    });
    // Queue a member writer behind the assignment's read guard, like a
    // status update would. It mutates only the friendly name: the salvage's
    // still-in-state guard checks status and detail, and this test is about
    // lock order, not the guard's verdict.
    let writer_members = Arc::clone(&swarm_members);
    let writer = tokio::spawn(async move {
        let mut members = writer_members.write().await;
        if let Some(member) = members.get_mut("worker") {
            member.friendly_name = Some("renamed".to_string());
        }
    });

    // The guarded salvage must complete under this contention instead of
    // waiting for a plans lock it can never get in the inverted order.
    let salvage_members = Arc::clone(&swarm_members);
    let salvage = tokio::spawn(async move {
        salvage_assignments_of_dead_member(
            "worker",
            "swarm-1",
            &salvage_members,
            &swarms_by_id,
            &swarm_plans,
            &swarm_coordinators,
            Some(("failed", "crashed")),
        )
        .await
    });

    let salvaged = tokio::time::timeout(std::time::Duration::from_secs(10), salvage)
        .await
        .expect("salvage must not freeze against the assignment path")
        .expect("salvage task panicked");
    let assignment_saw = tokio::time::timeout(std::time::Duration::from_secs(10), assignment)
        .await
        .expect("assignment must not freeze either")
        .expect("assignment task panicked");
    let _ = tokio::time::timeout(std::time::Duration::from_secs(10), writer)
        .await
        .expect("member writer must not freeze")
        .expect("writer task panicked");

    assert_eq!(salvaged.requeued_task_ids, vec!["task-1".to_string()]);
    assert!(assignment_saw.0 && assignment_saw.1);
}
