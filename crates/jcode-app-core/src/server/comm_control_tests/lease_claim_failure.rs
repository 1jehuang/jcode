// Lease-claim failure must fail the member and its plan item; before the fix
// the member stayed `queued` forever with nothing left to dispatch it.

#[tokio::test]
async fn assigned_task_run_marks_member_failed_when_lease_claim_fails() {
    let (_env, _runtime) = RuntimeEnvGuard::new();
    let swarm_id = "swarm-lease-claim";
    let target = "busy-worker";
    let mut item = plan_item("lease-task", "queued", "high", &[]);
    item.assigned_to = Some(target.to_string());
    let swarm_members = Arc::new(RwLock::new(HashMap::from([(
        target.to_string(),
        member(target, swarm_id, "queued"),
    )])));
    let swarms_by_id = Arc::new(RwLock::new(HashMap::from([(
        swarm_id.to_string(),
        HashSet::from([target.to_string()]),
    )])));
    let swarm_plans = Arc::new(RwLock::new(HashMap::from([(
        swarm_id.to_string(),
        VersionedPlan {
            items: vec![item],
            version: 1,
            participants: HashSet::from([target.to_string()]),
            task_progress: HashMap::new(),
        },
    )])));
    let swarm_coordinators = Arc::new(RwLock::new(HashMap::new()));
    let event_history = Arc::new(RwLock::new(VecDeque::new()));
    let event_counter = Arc::new(AtomicU64::new(1));
    let (swarm_event_tx, _rx) = broadcast::channel(32);

    let agent = named_assignment_test_agent(target).await;
    // Hold a live turn lease so the spawned run cannot claim the agent.
    let held_lease = agent.lock().await.claim_server_turn().expect("pre-claim");

    super::spawn_assigned_task_run(
        Arc::clone(&agent),
        target.to_string(),
        swarm_id.to_string(),
        "lease-task".to_string(),
        "do the work".to_string(),
        Arc::clone(&swarm_members),
        Arc::clone(&swarms_by_id),
        Arc::clone(&swarm_plans),
        Arc::clone(&swarm_coordinators),
        Arc::clone(&event_history),
        Arc::clone(&event_counter),
        swarm_event_tx,
    );
    // Fire-and-forget spawn: poll until the member flips out of `queued`.
    for _ in 0..100 {
        {
            let members = swarm_members.read().await;
            if members[target].status != "queued" {
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    drop(held_lease);

    let members = swarm_members.read().await;
    assert_eq!(
        members[target].status, "failed",
        "member must not stay queued after a failed lease claim"
    );
    let plans = swarm_plans.read().await;
    let item = plans[swarm_id]
        .items
        .iter()
        .find(|item| item.id == "lease-task")
        .expect("task exists");
    assert_eq!(item.status, "failed");
}
