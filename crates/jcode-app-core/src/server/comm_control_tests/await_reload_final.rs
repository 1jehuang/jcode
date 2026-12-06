#[tokio::test]
async fn await_members_returns_persisted_final_response_after_reload_retry() {
    let (_env, _runtime_dir) = RuntimeEnvGuard::new();
    let swarm_id = "swarm-d";
    let requester = "req";
    let key = crate::server::await_members_state::request_key(
        requester,
        swarm_id,
        &[],
        &["completed".to_string()],
        None,
    );
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    crate::server::await_members_state::save_state(
        &crate::server::await_members_state::PersistedAwaitMembersState {
            key,
            session_id: requester.to_string(),
            swarm_id: swarm_id.to_string(),
            target_status: vec!["completed".to_string()],
            requested_ids: vec![],
            mode: None,
            created_at_unix_ms: now_ms,
            deadline_unix_ms: now_ms + 60_000,
            background: false,
            notify: false,
            wake: false,
            final_response: Some(
                crate::server::await_members_state::PersistedAwaitMembersResult {
                    completed: true,
                    members: vec![crate::protocol::AwaitedMemberStatus {
                        session_id: "peer-1".to_string(),
                        friendly_name: Some("peer-1".to_string()),
                        status: "completed".to_string(),
                        done: true,
                        completion_report: None,
                    }],
                    summary: "All 1 members are done: peer-1".to_string(),
                    resolved_at_unix_ms: now_ms,
                },
            ),
        },
    );

    let await_runtime = AwaitMembersRuntime::default();
    let (client_tx, mut client_rx) = mpsc::unbounded_channel();
    let swarm_members = Arc::new(RwLock::new(HashMap::from([(
        requester.to_string(),
        member(requester, swarm_id, "ready"),
    )])));
    let swarms_by_id = Arc::new(RwLock::new(HashMap::from([(
        swarm_id.to_string(),
        HashSet::from([requester.to_string()]),
    )])));
    let (swarm_event_tx, _swarm_event_rx) = broadcast::channel(32);

    handle_comm_await_members(
        1,
        requester.to_string(),
        vec!["completed".to_string()],
        vec![],
        None,
        Some(60),
        false,
        false,
        false,
        CommAwaitMembersContext {
            client_event_tx: &client_tx,
            swarm_members: &swarm_members,
            swarms_by_id: &swarms_by_id,
            swarm_event_tx: &swarm_event_tx,
            await_members_runtime: &await_runtime,
        },
    )
    .await;

    match client_rx.recv().await.expect("response should arrive") {
        ServerEvent::CommAwaitMembersResponse {
            completed,
            summary,
            members,
            ..
        } => {
            assert!(completed);
            assert_eq!(summary, "All 1 members are done: peer-1");
            assert_eq!(members.len(), 1);
            assert_eq!(members[0].session_id, "peer-1");
        }
        other => panic!("expected CommAwaitMembersResponse, got {other:?}"),
    }
}

#[tokio::test]
async fn await_members_ignores_persisted_final_when_requested_member_is_queued_again() {
    let (_env, _runtime_dir) = RuntimeEnvGuard::new();
    let swarm_id = "swarm-requeue";
    let requester = "req";
    let peer = "peer-1";
    let target_status = vec!["completed".to_string()];
    let requested_ids = vec![peer.to_string()];
    let key = crate::server::await_members_state::request_key(
        requester,
        swarm_id,
        &requested_ids,
        &target_status,
        None,
    );
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    crate::server::await_members_state::save_state(
        &crate::server::await_members_state::PersistedAwaitMembersState {
            key,
            session_id: requester.to_string(),
            swarm_id: swarm_id.to_string(),
            target_status: target_status.clone(),
            requested_ids: requested_ids.clone(),
            mode: None,
            created_at_unix_ms: now_ms,
            deadline_unix_ms: now_ms + 60_000,
            background: false,
            notify: false,
            wake: false,
            final_response: Some(
                crate::server::await_members_state::PersistedAwaitMembersResult {
                    completed: true,
                    members: vec![crate::protocol::AwaitedMemberStatus {
                        session_id: peer.to_string(),
                        friendly_name: Some(peer.to_string()),
                        status: "completed".to_string(),
                        done: true,
                        completion_report: None,
                    }],
                    summary: "All 1 members are done: peer-1".to_string(),
                    resolved_at_unix_ms: now_ms,
                },
            ),
        },
    );

    let await_runtime = AwaitMembersRuntime::default();
    let (client_tx, mut client_rx) = mpsc::unbounded_channel();
    let swarm_members = Arc::new(RwLock::new(HashMap::from([
        (requester.to_string(), member(requester, swarm_id, "ready")),
        (peer.to_string(), member(peer, swarm_id, "queued")),
    ])));
    let swarms_by_id = Arc::new(RwLock::new(HashMap::from([(
        swarm_id.to_string(),
        HashSet::from([requester.to_string(), peer.to_string()]),
    )])));
    let (swarm_event_tx, _swarm_event_rx) = broadcast::channel(32);

    handle_comm_await_members(
        2,
        requester.to_string(),
        target_status,
        requested_ids,
        None,
        Some(5),
        false,
        false,
        false,
        CommAwaitMembersContext {
            client_event_tx: &client_tx,
            swarm_members: &swarm_members,
            swarms_by_id: &swarms_by_id,
            swarm_event_tx: &swarm_event_tx,
            await_members_runtime: &await_runtime,
        },
    )
    .await;

    assert!(
        tokio::time::timeout(Duration::from_millis(50), client_rx.recv())
            .await
            .is_err(),
        "stale persisted final response should not be replayed while the worker is queued again"
    );

    {
        let mut members = swarm_members.write().await;
        members.get_mut(peer).expect("peer exists").status = "completed".to_string();
    }
    let _ = swarm_event_tx.send(swarm_event(
        peer,
        swarm_id,
        SwarmEventType::StatusChange {
            old_status: "queued".to_string(),
            new_status: "completed".to_string(),
        },
    ));

    match tokio::time::timeout(Duration::from_secs(1), client_rx.recv())
        .await
        .expect("await response should arrive after completion")
        .expect("response should be sent")
    {
        ServerEvent::CommAwaitMembersResponse {
            completed, members, ..
        } => {
            assert!(completed);
            assert_eq!(members.len(), 1);
            assert_eq!(members[0].session_id, peer);
        }
        other => panic!("expected CommAwaitMembersResponse, got {other:?}"),
    }
}

#[tokio::test]
async fn await_members_refreshes_recovered_worker_status_name_and_report_after_finalized_failure() {
    let (_env, _runtime_dir) = RuntimeEnvGuard::new();
    let swarm_id = "swarm-recovered-after-failure";
    let requester = "req";
    let peer_a = "peer-1";
    let peer_b = "peer-2";
    let target_status = vec!["completed".to_string(), "failed".to_string()];
    let requested_ids = vec![peer_a.to_string(), peer_b.to_string()];

    let mut worker_a = member(peer_a, swarm_id, "running");
    worker_a.friendly_name = Some("worker-old".to_string());
    let mut worker_b = member(peer_b, swarm_id, "completed");
    worker_b.friendly_name = Some("helper".to_string());
    worker_b.latest_completion_report = Some("helper report".to_string());

    let await_runtime = AwaitMembersRuntime::default();
    let (client_tx, mut client_rx) = mpsc::unbounded_channel();
    let swarm_members = Arc::new(RwLock::new(HashMap::from([
        (requester.to_string(), member(requester, swarm_id, "ready")),
        (peer_a.to_string(), worker_a),
        (peer_b.to_string(), worker_b),
    ])));
    let swarms_by_id = Arc::new(RwLock::new(HashMap::from([(
        swarm_id.to_string(),
        HashSet::from([
            requester.to_string(),
            peer_a.to_string(),
            peer_b.to_string(),
        ]),
    )])));
    let (swarm_event_tx, _swarm_event_rx) = broadcast::channel(32);

    handle_comm_await_members(
        1,
        requester.to_string(),
        target_status.clone(),
        requested_ids.clone(),
        None,
        Some(10),
        false,
        false,
        false,
        CommAwaitMembersContext {
            client_event_tx: &client_tx,
            swarm_members: &swarm_members,
            swarms_by_id: &swarms_by_id,
            swarm_event_tx: &swarm_event_tx,
            await_members_runtime: &await_runtime,
        },
    )
    .await;

    {
        let mut members = swarm_members.write().await;
        let failed = members.get_mut(peer_a).expect("peer-1 exists");
        failed.status = "failed".to_string();
        failed.latest_completion_report = Some("initial failure report".to_string());
    }
    let _ = swarm_event_tx.send(swarm_event(
        peer_a,
        swarm_id,
        SwarmEventType::StatusChange {
            old_status: "running".to_string(),
            new_status: "failed".to_string(),
        },
    ));

    match tokio::time::timeout(Duration::from_secs(1), client_rx.recv())
        .await
        .expect("first finalized response should arrive")
        .expect("channel should stay open")
    {
        ServerEvent::CommAwaitMembersResponse {
            completed,
            summary,
            members,
            ..
        } => {
            assert!(completed);
            assert_eq!(summary, "All 2 members are done: worker-old, helper");
            assert_eq!(members[0].status, "failed");
            assert_eq!(members[0].friendly_name.as_deref(), Some("worker-old"));
            assert_eq!(
                members[0].completion_report.as_deref(),
                Some("initial failure report")
            );
        }
        other => panic!("expected CommAwaitMembersResponse, got {other:?}"),
    }

    {
        let mut members = swarm_members.write().await;
        let recovered = members.get_mut(peer_a).expect("peer-1 exists");
        recovered.friendly_name = Some("worker-recovered".to_string());
        recovered.status = "completed".to_string();
        recovered.latest_completion_report = Some("recovered completion report".to_string());
    }

    handle_comm_await_members(
        2,
        requester.to_string(),
        target_status,
        requested_ids,
        None,
        Some(10),
        false,
        false,
        false,
        CommAwaitMembersContext {
            client_event_tx: &client_tx,
            swarm_members: &swarm_members,
            swarms_by_id: &swarms_by_id,
            swarm_event_tx: &swarm_event_tx,
            await_members_runtime: &await_runtime,
        },
    )
    .await;

    match tokio::time::timeout(Duration::from_secs(1), client_rx.recv())
        .await
        .expect("second await response should arrive immediately")
        .expect("channel should stay open")
    {
        ServerEvent::CommAwaitMembersResponse {
            id,
            completed,
            summary,
            members,
            ..
        } => {
            assert_eq!(id, 2);
            assert!(completed);
            assert_eq!(summary, "All 2 members are done: worker-recovered, helper");
            assert_eq!(members.len(), 2);
            assert_eq!(members[0].session_id, peer_a);
            assert_eq!(
                members[0].friendly_name.as_deref(),
                Some("worker-recovered")
            );
            assert_eq!(members[0].status, "completed");
            assert!(members[0].done);
            assert_eq!(
                members[0].completion_report.as_deref(),
                Some("recovered completion report")
            );
            assert_eq!(members[1].session_id, peer_b);
            assert_eq!(members[1].status, "completed");
            assert_eq!(
                members[1].completion_report.as_deref(),
                Some("helper report")
            );
        }
        other => panic!("expected CommAwaitMembersResponse, got {other:?}"),
    }
}

#[tokio::test]
async fn await_members_refreshes_report_only_update_after_finalized_completion() {
    let (_env, _runtime_dir) = RuntimeEnvGuard::new();
    let swarm_id = "swarm-report-only-update";
    let requester = "req";
    let peer = "peer-1";
    let target_status = vec!["completed".to_string()];
    let requested_ids = vec![peer.to_string()];

    let await_runtime = AwaitMembersRuntime::default();
    let (client_tx, mut client_rx) = mpsc::unbounded_channel();
    let swarm_members = Arc::new(RwLock::new(HashMap::from([
        (requester.to_string(), member(requester, swarm_id, "ready")),
        (peer.to_string(), member(peer, swarm_id, "running")),
    ])));
    let swarms_by_id = Arc::new(RwLock::new(HashMap::from([(
        swarm_id.to_string(),
        HashSet::from([requester.to_string(), peer.to_string()]),
    )])));
    let (swarm_event_tx, _swarm_event_rx) = broadcast::channel(32);

    handle_comm_await_members(
        1,
        requester.to_string(),
        target_status.clone(),
        requested_ids.clone(),
        None,
        Some(10),
        false,
        false,
        false,
        CommAwaitMembersContext {
            client_event_tx: &client_tx,
            swarm_members: &swarm_members,
            swarms_by_id: &swarms_by_id,
            swarm_event_tx: &swarm_event_tx,
            await_members_runtime: &await_runtime,
        },
    )
    .await;

    {
        let mut members = swarm_members.write().await;
        let worker = members.get_mut(peer).expect("peer exists");
        worker.status = "completed".to_string();
        worker.latest_completion_report = Some("initial completion report".to_string());
    }
    let _ = swarm_event_tx.send(swarm_event(
        peer,
        swarm_id,
        SwarmEventType::StatusChange {
            old_status: "running".to_string(),
            new_status: "completed".to_string(),
        },
    ));

    match tokio::time::timeout(Duration::from_secs(1), client_rx.recv())
        .await
        .expect("first response should arrive")
        .expect("channel should stay open")
    {
        ServerEvent::CommAwaitMembersResponse { members, .. } => {
            assert_eq!(
                members[0].completion_report.as_deref(),
                Some("initial completion report")
            );
        }
        other => panic!("expected CommAwaitMembersResponse, got {other:?}"),
    }

    {
        let mut members = swarm_members.write().await;
        members
            .get_mut(peer)
            .expect("peer exists")
            .latest_completion_report = Some("updated completion report".to_string());
    }

    handle_comm_await_members(
        2,
        requester.to_string(),
        target_status,
        requested_ids,
        None,
        Some(10),
        false,
        false,
        false,
        CommAwaitMembersContext {
            client_event_tx: &client_tx,
            swarm_members: &swarm_members,
            swarms_by_id: &swarms_by_id,
            swarm_event_tx: &swarm_event_tx,
            await_members_runtime: &await_runtime,
        },
    )
    .await;

    match tokio::time::timeout(Duration::from_secs(1), client_rx.recv())
        .await
        .expect("second response should arrive")
        .expect("channel should stay open")
    {
        ServerEvent::CommAwaitMembersResponse {
            id,
            completed,
            members,
            ..
        } => {
            assert_eq!(id, 2);
            assert!(completed);
            assert_eq!(members[0].status, "completed");
            assert_eq!(
                members[0].completion_report.as_deref(),
                Some("updated completion report")
            );
        }
        other => panic!("expected CommAwaitMembersResponse, got {other:?}"),
    }
}

#[tokio::test]
async fn await_members_any_mode_refreshes_stale_snapshot_after_finalization() {
    let (_env, _runtime_dir) = RuntimeEnvGuard::new();
    let swarm_id = "swarm-any-stale-snapshot";
    let requester = "req";
    let peer_a = "peer-a";
    let peer_b = "peer-b";
    let target_status = vec!["completed".to_string(), "failed".to_string()];
    let requested_ids = vec![peer_a.to_string(), peer_b.to_string()];

    let await_runtime = AwaitMembersRuntime::default();
    let (client_tx, mut client_rx) = mpsc::unbounded_channel();
    let swarm_members = Arc::new(RwLock::new(HashMap::from([
        (requester.to_string(), member(requester, swarm_id, "ready")),
        (peer_a.to_string(), member(peer_a, swarm_id, "running")),
        (peer_b.to_string(), member(peer_b, swarm_id, "running")),
    ])));
    let swarms_by_id = Arc::new(RwLock::new(HashMap::from([(
        swarm_id.to_string(),
        HashSet::from([
            requester.to_string(),
            peer_a.to_string(),
            peer_b.to_string(),
        ]),
    )])));
    let (swarm_event_tx, _swarm_event_rx) = broadcast::channel(32);

    handle_comm_await_members(
        1,
        requester.to_string(),
        target_status.clone(),
        requested_ids.clone(),
        Some("any".to_string()),
        Some(10),
        false,
        false,
        false,
        CommAwaitMembersContext {
            client_event_tx: &client_tx,
            swarm_members: &swarm_members,
            swarms_by_id: &swarms_by_id,
            swarm_event_tx: &swarm_event_tx,
            await_members_runtime: &await_runtime,
        },
    )
    .await;

    {
        let mut members = swarm_members.write().await;
        let first = members.get_mut(peer_a).expect("peer-a exists");
        first.status = "failed".to_string();
        first.latest_completion_report = Some("peer-a old failure".to_string());
    }
    let _ = swarm_event_tx.send(swarm_event(
        peer_a,
        swarm_id,
        SwarmEventType::StatusChange {
            old_status: "running".to_string(),
            new_status: "failed".to_string(),
        },
    ));

    match tokio::time::timeout(Duration::from_secs(1), client_rx.recv())
        .await
        .expect("first any-mode response should arrive")
        .expect("channel should stay open")
    {
        ServerEvent::CommAwaitMembersResponse {
            completed,
            summary,
            members,
            ..
        } => {
            assert!(completed);
            assert_eq!(summary, "Matched 1 member: peer-a");
            assert_eq!(members[0].status, "failed");
            assert!(members[0].done);
            assert_eq!(members[1].status, "running");
            assert!(!members[1].done);
        }
        other => panic!("expected CommAwaitMembersResponse, got {other:?}"),
    }

    {
        let mut members = swarm_members.write().await;
        let first = members.get_mut(peer_a).expect("peer-a exists");
        first.status = "completed".to_string();
        first.latest_completion_report = Some("peer-a recovered".to_string());
        let second = members.get_mut(peer_b).expect("peer-b exists");
        second.friendly_name = Some("worker-b".to_string());
        second.status = "completed".to_string();
        second.latest_completion_report = Some("peer-b finished".to_string());
    }

    handle_comm_await_members(
        2,
        requester.to_string(),
        target_status,
        requested_ids,
        Some("any".to_string()),
        Some(10),
        false,
        false,
        false,
        CommAwaitMembersContext {
            client_event_tx: &client_tx,
            swarm_members: &swarm_members,
            swarms_by_id: &swarms_by_id,
            swarm_event_tx: &swarm_event_tx,
            await_members_runtime: &await_runtime,
        },
    )
    .await;

    match tokio::time::timeout(Duration::from_secs(1), client_rx.recv())
        .await
        .expect("second any-mode response should arrive")
        .expect("channel should stay open")
    {
        ServerEvent::CommAwaitMembersResponse {
            id,
            completed,
            summary,
            members,
            ..
        } => {
            assert_eq!(id, 2);
            assert!(completed);
            assert_eq!(summary, "Matched 2 members: peer-a, worker-b");
            assert_eq!(members[0].status, "completed");
            assert!(members[0].done);
            assert_eq!(
                members[0].completion_report.as_deref(),
                Some("peer-a recovered")
            );
            assert_eq!(members[1].friendly_name.as_deref(), Some("worker-b"));
            assert_eq!(members[1].status, "completed");
            assert!(members[1].done);
            assert_eq!(
                members[1].completion_report.as_deref(),
                Some("peer-b finished")
            );
        }
        other => panic!("expected CommAwaitMembersResponse, got {other:?}"),
    }
}

#[tokio::test]
async fn await_members_uses_durable_final_fallback_when_all_requested_members_are_unavailable() {
    let (_env, _runtime_dir) = RuntimeEnvGuard::new();
    let swarm_id = "swarm-reload-explicit-ids";
    let requester = "req";
    let peer_a = "peer-1";
    let peer_b = "peer-2";
    let target_status = vec!["completed".to_string()];
    let requested_ids = vec![peer_a.to_string(), peer_b.to_string()];

    let mut worker_a = member(peer_a, swarm_id, "running");
    worker_a.friendly_name = Some("alpha".to_string());
    let mut worker_b = member(peer_b, swarm_id, "completed");
    worker_b.friendly_name = Some("beta".to_string());
    worker_b.latest_completion_report = Some("beta report".to_string());

    let await_runtime = AwaitMembersRuntime::default();
    let (client_tx, mut client_rx) = mpsc::unbounded_channel();
    let swarm_members = Arc::new(RwLock::new(HashMap::from([
        (requester.to_string(), member(requester, swarm_id, "ready")),
        (peer_a.to_string(), worker_a),
        (peer_b.to_string(), worker_b),
    ])));
    let swarms_by_id = Arc::new(RwLock::new(HashMap::from([(
        swarm_id.to_string(),
        HashSet::from([
            requester.to_string(),
            peer_a.to_string(),
            peer_b.to_string(),
        ]),
    )])));
    let (swarm_event_tx, _swarm_event_rx) = broadcast::channel(32);

    handle_comm_await_members(
        1,
        requester.to_string(),
        target_status.clone(),
        requested_ids.clone(),
        None,
        Some(10),
        false,
        false,
        false,
        CommAwaitMembersContext {
            client_event_tx: &client_tx,
            swarm_members: &swarm_members,
            swarms_by_id: &swarms_by_id,
            swarm_event_tx: &swarm_event_tx,
            await_members_runtime: &await_runtime,
        },
    )
    .await;

    {
        let mut members = swarm_members.write().await;
        let worker = members.get_mut(peer_a).expect("peer-1 exists");
        worker.status = "completed".to_string();
        worker.latest_completion_report = Some("alpha report".to_string());
    }
    let _ = swarm_event_tx.send(swarm_event(
        peer_a,
        swarm_id,
        SwarmEventType::StatusChange {
            old_status: "running".to_string(),
            new_status: "completed".to_string(),
        },
    ));

    let _ = tokio::time::timeout(Duration::from_secs(1), client_rx.recv())
        .await
        .expect("initial wait should finalize")
        .expect("channel should stay open");

    // Simulate reload where both explicitly requested workers are unavailable.
    let reloaded_members = Arc::new(RwLock::new(HashMap::from([(
        requester.to_string(),
        member(requester, swarm_id, "ready"),
    )])));
    let reloaded_swarms = Arc::new(RwLock::new(HashMap::from([(
        swarm_id.to_string(),
        HashSet::from([requester.to_string()]),
    )])));
    let reloaded_runtime = AwaitMembersRuntime::default();

    handle_comm_await_members(
        2,
        requester.to_string(),
        target_status,
        requested_ids,
        None,
        Some(10),
        false,
        false,
        false,
        CommAwaitMembersContext {
            client_event_tx: &client_tx,
            swarm_members: &reloaded_members,
            swarms_by_id: &reloaded_swarms,
            swarm_event_tx: &swarm_event_tx,
            await_members_runtime: &reloaded_runtime,
        },
    )
    .await;

    match tokio::time::timeout(Duration::from_secs(1), client_rx.recv())
        .await
        .expect("reload fallback response should arrive immediately")
        .expect("channel should stay open")
    {
        ServerEvent::CommAwaitMembersResponse {
            id,
            completed,
            summary,
            members,
            ..
        } => {
            assert_eq!(id, 2);
            assert!(completed);
            assert_eq!(summary, "All 2 members are done: alpha, beta");
            assert_eq!(members.len(), 2);
            assert_eq!(members[0].session_id, peer_a);
            assert_eq!(members[0].friendly_name.as_deref(), Some("alpha"));
            assert_eq!(members[0].status, "completed");
            assert!(members[0].done);
            assert_eq!(
                members[0].completion_report.as_deref(),
                Some("alpha report")
            );
            assert_eq!(members[1].session_id, peer_b);
            assert_eq!(members[1].friendly_name.as_deref(), Some("beta"));
            assert_eq!(members[1].status, "completed");
            assert!(members[1].done);
            assert_eq!(members[1].completion_report.as_deref(), Some("beta report"));
        }
        other => panic!("expected CommAwaitMembersResponse, got {other:?}"),
    }
}

#[tokio::test]
async fn await_members_unavailable_member_without_durable_result_stays_unfinished_and_keeps_pending_deadline()
 {
    let (_env, _runtime_dir) = RuntimeEnvGuard::new();
    let swarm_id = "swarm-unavailable-pending";
    let requester = "req";
    let peer_live = "peer-live";
    let peer_missing = "peer-missing";
    let target_status = vec!["completed".to_string()];
    let requested_ids = vec![peer_live.to_string(), peer_missing.to_string()];
    let key = crate::server::await_members_state::request_key(
        requester,
        swarm_id,
        &requested_ids,
        &target_status,
        None,
    );

    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let initial_deadline = now_ms + 200;
    crate::server::await_members_state::save_state(
        &crate::server::await_members_state::PersistedAwaitMembersState {
            key: key.clone(),
            session_id: requester.to_string(),
            swarm_id: swarm_id.to_string(),
            target_status: target_status.clone(),
            requested_ids: requested_ids.clone(),
            mode: None,
            created_at_unix_ms: now_ms,
            deadline_unix_ms: initial_deadline,
            background: false,
            notify: false,
            wake: false,
            final_response: None,
        },
    );

    let await_runtime = AwaitMembersRuntime::default();
    let (client_tx, mut client_rx) = mpsc::unbounded_channel();
    let swarm_members = Arc::new(RwLock::new(HashMap::from([
        (requester.to_string(), member(requester, swarm_id, "ready")),
        (
            peer_live.to_string(),
            member(peer_live, swarm_id, "completed"),
        ),
    ])));
    let swarms_by_id = Arc::new(RwLock::new(HashMap::from([(
        swarm_id.to_string(),
        HashSet::from([requester.to_string(), peer_live.to_string()]),
    )])));
    let (swarm_event_tx, _swarm_event_rx) = broadcast::channel(32);

    let started = Instant::now();
    handle_comm_await_members(
        1,
        requester.to_string(),
        target_status.clone(),
        requested_ids.clone(),
        None,
        Some(3600),
        false,
        false,
        false,
        CommAwaitMembersContext {
            client_event_tx: &client_tx,
            swarm_members: &swarm_members,
            swarms_by_id: &swarms_by_id,
            swarm_event_tx: &swarm_event_tx,
            await_members_runtime: &await_runtime,
        },
    )
    .await;

    let persisted_after_retry = crate::server::await_members_state::load_state(&key)
        .expect("pending state should remain persisted");
    assert!(
        persisted_after_retry.is_pending(),
        "unavailable member without durable result must keep wait pending"
    );
    assert_eq!(
        persisted_after_retry.deadline_unix_ms, initial_deadline,
        "pending wait deadline must stay unchanged across retries"
    );

    match tokio::time::timeout(Duration::from_secs(1), client_rx.recv())
        .await
        .expect("pending wait should expire at original deadline")
        .expect("channel should stay open")
    {
        ServerEvent::CommAwaitMembersResponse {
            completed,
            summary,
            members,
            ..
        } => {
            assert!(
                started.elapsed() < Duration::from_secs(1),
                "original pending deadline must not be extended by retry timeout_secs"
            );
            assert!(!completed);
            assert!(summary.contains("Timed out"));
            assert!(summary.contains("peer-missing (unknown)"));
            assert_eq!(members.len(), 2);
            assert_eq!(members[0].session_id, peer_live);
            assert!(members[0].done);
            assert_eq!(members[1].session_id, peer_missing);
            assert_eq!(members[1].status, "unknown");
            assert!(
                !members[1].done,
                "unavailable member without a durable result must remain unfinished"
            );
        }
        other => panic!("expected CommAwaitMembersResponse, got {other:?}"),
    }
}

#[tokio::test]
async fn await_members_does_not_replay_durable_result_when_another_unavailable_member_lacks_one() {
    let (_env, _runtime_dir) = RuntimeEnvGuard::new();
    let swarm_id = "swarm-partial-durable";
    let requester = "req";
    let peer_done = "peer-done";
    let peer_unseen = "peer-unseen";
    let target_status = vec!["completed".to_string()];
    let key = crate::server::await_members_state::request_key(
        requester,
        swarm_id,
        &[],
        &target_status,
        None,
    );
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    crate::server::await_members_state::save_state(
        &crate::server::await_members_state::PersistedAwaitMembersState {
            key: key.clone(),
            session_id: requester.to_string(),
            swarm_id: swarm_id.to_string(),
            target_status: target_status.clone(),
            requested_ids: vec![],
            mode: None,
            created_at_unix_ms: now_ms,
            deadline_unix_ms: now_ms + 60_000,
            background: false,
            notify: false,
            wake: false,
            final_response: Some(
                crate::server::await_members_state::PersistedAwaitMembersResult {
                    completed: true,
                    members: vec![crate::protocol::AwaitedMemberStatus {
                        session_id: peer_done.to_string(),
                        friendly_name: Some(peer_done.to_string()),
                        status: "completed".to_string(),
                        done: true,
                        completion_report: Some("done report".to_string()),
                    }],
                    summary: "All 1 members are done: peer-done".to_string(),
                    resolved_at_unix_ms: now_ms,
                },
            ),
        },
    );

    let await_runtime = AwaitMembersRuntime::default();
    let (client_tx, mut client_rx) = mpsc::unbounded_channel();
    let swarm_members = Arc::new(RwLock::new(HashMap::from([(
        requester.to_string(),
        member(requester, swarm_id, "ready"),
    )])));
    // `peer_unseen` is registered in the swarm directory but unavailable in
    // `swarm_members`, and has no durable result in `final_response`.
    let swarms_by_id = Arc::new(RwLock::new(HashMap::from([(
        swarm_id.to_string(),
        HashSet::from([
            requester.to_string(),
            peer_done.to_string(),
            peer_unseen.to_string(),
        ]),
    )])));
    let (swarm_event_tx, _swarm_event_rx) = broadcast::channel(32);

    handle_comm_await_members(
        1,
        requester.to_string(),
        target_status,
        vec![],
        None,
        Some(0),
        false,
        false,
        false,
        CommAwaitMembersContext {
            client_event_tx: &client_tx,
            swarm_members: &swarm_members,
            swarms_by_id: &swarms_by_id,
            swarm_event_tx: &swarm_event_tx,
            await_members_runtime: &await_runtime,
        },
    )
    .await;

    match tokio::time::timeout(Duration::from_secs(1), client_rx.recv())
        .await
        .expect("zero-timeout wait should resolve")
        .expect("channel should stay open")
    {
        ServerEvent::CommAwaitMembersResponse {
            completed, members, ..
        } => {
            assert!(
                !completed,
                "unavailable member without durable result must not be treated as finished"
            );
            let unseen = members
                .iter()
                .find(|m| m.session_id == peer_unseen)
                .expect("peer-unseen should be reported");
            assert_eq!(unseen.status, "unknown");
            assert!(!unseen.done);
        }
        other => panic!("expected CommAwaitMembersResponse, got {other:?}"),
    }
}
