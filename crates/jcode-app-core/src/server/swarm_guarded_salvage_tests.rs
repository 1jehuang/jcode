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
