use super::super::swarm_persistence::{PersistedSwarmMember, PersistedVersionedPlan};
use super::*;
use crate::session::Session;
use jcode_swarm_core::{SwarmLifecycleStatus, SwarmMemberRecord, SwarmRole};
use std::collections::HashMap;
use std::sync::Arc;

struct TestHome {
    _lock: std::sync::MutexGuard<'static, ()>,
    _dir: tempfile::TempDir,
    home: Option<std::ffi::OsString>,
    runtime: Option<std::ffi::OsString>,
}
impl TestHome {
    fn new() -> Self {
        let lock = storage::lock_test_env();
        let dir = tempfile::tempdir().unwrap();
        let home = jcode_env::var_os("JCODE_HOME");
        let runtime = jcode_env::var_os("JCODE_RUNTIME_DIR");
        crate::env::set_var("JCODE_HOME", dir.path());
        crate::env::set_var("JCODE_RUNTIME_DIR", dir.path().join("runtime"));
        Self {
            _lock: lock,
            _dir: dir,
            home,
            runtime,
        }
    }
}
impl Drop for TestHome {
    fn drop(&mut self) {
        for (key, value) in [
            ("JCODE_HOME", self.home.take()),
            ("JCODE_RUNTIME_DIR", self.runtime.take()),
        ] {
            if let Some(value) = value {
                crate::env::set_var(key, value);
            } else {
                crate::env::remove_var(key);
            }
        }
    }
}
fn state() -> SwarmState {
    SwarmState::new(
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
        HashMap::new(),
    )
}
fn agents() -> SessionAgents {
    Arc::new(crate::server::session_manager::SessionManager::from_agents(
        HashMap::new(),
    ))
}
fn member(id: &str, swarm: &str) -> PersistedSwarmMember {
    PersistedSwarmMember {
        record: SwarmMemberRecord {
            session_id: id.into(),
            working_dir: None,
            swarm_id: Some(swarm.into()),
            swarm_enabled: true,
            status: SwarmLifecycleStatus::Ready,
            detail: None,
            task_label: Some("owned lane".into()),
            friendly_name: Some(id.into()),
            report_back_to_session_id: None,
            latest_completion_report: Some("checkpoint".into()),
            role: SwarmRole::Agent,
            is_headless: true,
        },
        terminal_since_unix_ms: None,
        hook_identity: None,
    }
}
fn swarm(id: &str, ids: &[&str]) -> PersistedSwarmState {
    PersistedSwarmState {
        swarm_id: id.into(),
        plan: None,
        coordinator_session_id: ids.first().map(|s| s.to_string()),
        members: ids.iter().map(|id_| member(id_, id)).collect(),
        updated_at_unix_ms: 1_000_000,
    }
}
fn bundle(swarms: Vec<PersistedSwarmState>, ids: &[&str]) -> GroupTransferBundle {
    GroupTransferBundle {
        version: 1,
        transfer_id: "test-transfer".into(),
        destination_host: "cloud".into(),
        sessions: ids
            .iter()
            .map(|id| GroupTransferSession {
                session_id: id.to_string(),
                epoch: 1,
                previous_lease: None,
            })
            .collect(),
        swarms,
    }
}
fn save_session(id: &str, epoch: u64) -> Session {
    let mut session = Session::create_with_id(id.into(), None, None);
    session.migration_epoch = epoch;
    session.save_prepared().unwrap();
    session
}
fn inbound_lease(id: &str, epoch: u64) {
    storage::write_session_lease(&SessionLease {
        session_id: id.into(),
        epoch,
        away_host: Some(INBOUND_HOST.into()),
        repo_root: None,
        last_sync_snapshot: None,
        last_sync_head: None,
        updated_at: "now".into(),
    })
    .unwrap();
}

#[test]
fn closure_includes_entire_swarm_and_external_report_owner_but_not_unrelated() {
    let mut a = swarm("a", &["leader", "worker"]);
    a.members[1].record.report_back_to_session_id = Some("outer".into());
    let b = swarm("b", &["outer", "sibling"]);
    let c = swarm("unrelated", &["untouched"]);
    let (sessions, swarms) = expand_selection(
        &GroupTransferSelection {
            session_ids: vec!["worker".into(), "independent".into()],
            swarm_ids: vec![],
        },
        &[a, b, c],
    )
    .unwrap();
    assert_eq!(
        sessions,
        ["independent", "leader", "outer", "sibling", "worker"]
            .map(str::to_string)
            .into()
    );
    assert_eq!(swarms, ["a", "b"].map(str::to_string).into());
}

#[test]
fn rejects_incomplete_or_forged_bundle() {
    let mut transfer = bundle(vec![swarm("a", &["leader", "worker"])], &["leader"]);
    assert!(validate_bundle(&transfer).is_err());
    transfer.sessions.push(GroupTransferSession {
        session_id: "../escape".into(),
        epoch: 1,
        previous_lease: None,
    });
    assert!(validate_bundle(&transfer).is_err());
    let mut transfer = bundle(vec![], &["leader"]);
    local_lease_value(&mut transfer);
    assert!(validate_bundle(&transfer).is_err());
}
fn local_lease_value(transfer: &mut GroupTransferBundle) {
    transfer.sessions[0].previous_lease = Some(SessionLease {
        session_id: "victim".into(),
        epoch: 0,
        away_host: None,
        repo_root: None,
        last_sync_snapshot: None,
        last_sync_head: None,
        updated_at: "now".into(),
    });
}

#[tokio::test]
async fn prepare_rejects_busy_gate_then_fences_and_abort_restores() {
    let _home = TestHome::new();
    let mut stale = save_session("independent", 0);
    let agents = agents();
    let state = state();
    let gate = crate::runtime_activity::ActivityGate::default();
    let inspected = handle_with_gate(
        "group_transfer:inspect:{\"session_ids\":[\"independent\"]}",
        &agents,
        &state,
        &gate,
    )
    .await
    .unwrap()
    .unwrap();
    let mut expected: GroupTransferBundle = serde_json::from_str(&inspected).unwrap();
    expected.destination_host = "cloud".into();
    let command = format!(
        "group_transfer:prepare:{}",
        serde_json::json!({"session_ids":["independent"],"destination_host":"cloud","expected":expected})
    );
    let active = gate.try_enter().unwrap();
    assert!(
        handle_with_gate(&command, &agents, &state, &gate)
            .await
            .unwrap_err()
            .to_string()
            .contains("busy")
    );
    assert!(storage::read_session_lease("independent").is_none());
    drop(active);
    let result = handle_with_gate(&command, &agents, &state, &gate)
        .await
        .unwrap()
        .unwrap();
    let transfer: GroupTransferBundle = serde_json::from_str(&result).unwrap();
    assert_eq!(transfer.sessions[0].epoch, 1);
    assert!(matches!(
        stale.migration_lease_block(),
        Some(storage::SessionLeaseBlock::MovedAway { .. })
    ));
    stale.title = Some("must not persist".into());
    stale.save_prepared().unwrap();
    assert_ne!(Session::load("independent").unwrap().title, stale.title);
    handle_with_gate(
        &format!("group_transfer:abort:{result}"),
        &agents,
        &state,
        &gate,
    )
    .await
    .unwrap();
    assert!(stale.migration_lease_block().is_none());
    handle_with_gate(
        &format!("group_transfer:abort:{result}"),
        &agents,
        &state,
        &gate,
    )
    .await
    .unwrap();
    assert!(
        handle_with_gate(&command, &agents, &state, &gate)
            .await
            .unwrap_err()
            .to_string()
            .contains("cancelled")
    );
}

#[tokio::test]
async fn import_preserves_unrelated_state_and_plan_without_starting_agents() {
    let _home = TestHome::new();
    let agents = agents();
    let state = state();
    let unrelated = bundle(vec![swarm("unrelated", &["untouched"])], &["untouched"]);
    save_session("untouched", 1);
    inbound_lease("untouched", 1);
    import_bundle(&unrelated, &agents, &state).await.unwrap();
    let before =
        serde_json::to_value(swarm_persistence::read_transfer_snapshot("unrelated").unwrap())
            .unwrap();
    let mut selected = swarm("selected", &["leader", "worker"]);
    selected.plan = Some(PersistedVersionedPlan {
        version: 7,
        participants: vec!["leader".into(), "worker".into()],
        task_progress: HashMap::new(),
        items: vec![crate::plan::PlanItem {
            content: "work".into(),
            status: "running".into(),
            priority: "high".into(),
            id: "task".into(),
            subsystem: None,
            file_scope: vec![],
            blocked_by: vec![],
            assigned_to: Some("worker".into()),
        }],
    });
    let selected = bundle(vec![selected], &["leader", "worker", "independent"]);
    for session in &selected.sessions {
        save_session(&session.session_id, 1);
        inbound_lease(&session.session_id, 1);
    }
    import_bundle(&selected, &agents, &state).await.unwrap();
    assert!(
        !storage::read_session_lease("worker").unwrap().is_here(),
        "import must not activate before transport commits"
    );
    assert!(
        agents.read().await.is_empty(),
        "import must not auto-resume any session"
    );
    assert_eq!(state.members.read().await["worker"].status, "stopped");
    assert_eq!(
        state.members.read().await["worker"].task_label.as_deref(),
        Some("owned lane")
    );
    assert_eq!(state.coordinators.read().await["selected"], "leader");
    let plans = state.plans.read().await;
    assert_eq!(plans["selected"].version, 7);
    assert_eq!(
        plans["selected"].items[0].assigned_to.as_deref(),
        Some("worker")
    );
    assert_eq!(plans["selected"].items[0].status, "running_stale");
    drop(plans);
    let after =
        serde_json::to_value(swarm_persistence::read_transfer_snapshot("unrelated").unwrap())
            .unwrap();
    assert_eq!(before, after);
    let conflict = bundle(vec![swarm("unrelated", &["leader"])], &["leader"]);
    assert!(
        validate_destination(&conflict, &agents, &state)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn import_restores_worker_hook_identity() {
    let _home = TestHome::new();
    let agents = agents();
    let state = state();
    let identity = crate::hooks::SwarmIdentity {
        swarm_id: "hook-swarm".into(),
        coordinator_session_id: "hook-leader".into(),
        parent_session_id: "hook-leader".into(),
        label: Some("task".into()),
        agent_type: Some("reviewer".into()),
    };
    let mut group = swarm("hook-swarm", &["hook-leader", "hook-worker"]);
    group.members[1].hook_identity = Some(identity.clone());
    let transfer = bundle(vec![group], &["hook-leader", "hook-worker"]);
    for session in &transfer.sessions {
        save_session(&session.session_id, 1);
        inbound_lease(&session.session_id, 1);
    }
    crate::hooks::forget_swarm_identity("hook-worker");
    import_bundle(&transfer, &agents, &state).await.unwrap();
    assert_eq!(
        crate::hooks::swarm_identity("hook-worker"),
        Some(identity),
        "an imported worker must keep its swarm hook identity"
    );
    assert_eq!(crate::hooks::swarm_identity("hook-leader"), None);
    crate::hooks::forget_swarm_identity("hook-worker");
}

#[tokio::test]
async fn import_rejects_stale_destination_before_mutating_swarm_state() {
    let _home = TestHome::new();
    save_session("worker", 0);
    let state = state();
    let transfer = bundle(vec![swarm("selected", &["worker"])], &["worker"]);
    assert!(import_bundle(&transfer, &agents(), &state).await.is_err());
    assert!(state.members.read().await.is_empty());
}

#[tokio::test]
async fn abort_before_late_prepare_is_idempotent_and_durably_cancels() {
    let _home = TestHome::new();
    save_session("worker", 0);
    let sessions = agents();
    let state = state();
    let gate = crate::runtime_activity::ActivityGate::default();
    let expected = bundle(vec![], &["worker"]);
    let abort = format!(
        "group_transfer:abort:{}",
        serde_json::to_string(&expected).unwrap()
    );
    handle_with_gate(&abort, &sessions, &state, &gate)
        .await
        .unwrap();
    handle_with_gate(&abort, &sessions, &state, &gate)
        .await
        .unwrap();
    let prepare = format!(
        "group_transfer:prepare:{}",
        serde_json::json!({"session_ids":["worker"],"destination_host":"cloud","expected":expected})
    );
    assert!(
        handle_with_gate(&prepare, &sessions, &state, &gate)
            .await
            .unwrap_err()
            .to_string()
            .contains("cancelled")
    );
    assert!(storage::read_session_lease("worker").is_none());
}

#[tokio::test]
async fn changed_expected_epoch_never_partially_fences_group() {
    let _home = TestHome::new();
    save_session("one", 0);
    save_session("two", 0);
    let sessions = agents();
    let state = state();
    let gate = crate::runtime_activity::ActivityGate::default();
    let mut expected = bundle(vec![], &["one", "two"]);
    expected.sessions[1].epoch = 55;
    let prepare = format!(
        "group_transfer:prepare:{}",
        serde_json::json!({"session_ids":["one","two"],"destination_host":"cloud","expected":expected})
    );
    assert!(
        handle_with_gate(&prepare, &sessions, &state, &gate)
            .await
            .unwrap_err()
            .to_string()
            .contains("changed")
    );
    assert!(storage::read_session_lease("one").is_none());
    assert!(storage::read_session_lease("two").is_none());
}

#[tokio::test]
async fn reserve_fences_before_install_and_import_keeps_members_blocked() {
    let _home = TestHome::new();
    let sessions = agents();
    let state = state();
    let gate = crate::runtime_activity::ActivityGate::default();
    let mut expected = bundle(vec![swarm("selected", &["worker"])], &["worker"]);
    expected.swarms[0].members[0].record.working_dir = Some("/source/project".into());
    let payload = serde_json::to_string(&expected).unwrap();
    let reserve = format!("group_transfer:reserve:{payload}");
    handle_with_gate(&reserve, &sessions, &state, &gate)
        .await
        .unwrap();
    handle_with_gate(&reserve, &sessions, &state, &gate)
        .await
        .unwrap();
    let mut session = Session::create_with_id("worker".into(), None, None);
    session.migration_epoch = 1;
    session.working_dir = Some("/destination/project".into());
    assert!(session.migration_lease_block().is_some());
    // The transport installs the already-validated full snapshot, not a save
    // by a running agent (which the pending lease intentionally prohibits).
    storage::write_json_fast(&crate::session::session_path("worker").unwrap(), &session).unwrap();
    handle_with_gate(
        &format!("group_transfer:import:{payload}"),
        &sessions,
        &state,
        &gate,
    )
    .await
    .unwrap();
    assert!(session.migration_lease_block().is_some());
    assert!(sessions.read().await.is_empty());
    assert_eq!(state.members.read().await["worker"].status, "stopped");
    assert_eq!(
        state.members.read().await["worker"].working_dir.as_deref(),
        Some(std::path::Path::new("/destination/project"))
    );
}

struct IdleProvider;

#[async_trait::async_trait]
impl crate::provider::Provider for IdleProvider {
    async fn complete(
        &self,
        _: &[crate::message::Message],
        _: &[crate::message::ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> anyhow::Result<crate::provider::EventStream> {
        anyhow::bail!("transfer must never call a model")
    }
    fn name(&self) -> &str {
        "mock"
    }
    fn fork(&self) -> Arc<dyn crate::provider::Provider> {
        Arc::new(Self)
    }
}

#[tokio::test]
async fn live_agents_are_reserved_together_then_only_selected_agents_evicted() {
    let _home = TestHome::new();
    let sessions = agents();
    let state = state();
    let gate = crate::runtime_activity::ActivityGate::default();
    let make_agent = |id: &str| {
        Arc::new(tokio::sync::Mutex::new(
            crate::agent::Agent::new_with_session(
                Arc::new(IdleProvider),
                crate::tool::Registry::empty(),
                save_session(id, 0),
                None,
            ),
        ))
    };
    let one = make_agent("one");
    let two = make_agent("two");
    let unrelated = make_agent("unrelated");
    for (id, agent) in [
        ("one".into(), one.clone()),
        ("two".into(), two.clone()),
        ("unrelated".into(), unrelated.clone()),
    ] {
        sessions.register_new(id, agent).await.unwrap();
    }
    let raw = handle_with_gate(
        "group_transfer:inspect:{\"session_ids\":[\"one\",\"two\"]}",
        &sessions,
        &state,
        &gate,
    )
    .await
    .unwrap()
    .unwrap();
    let mut expected: GroupTransferBundle = serde_json::from_str(&raw).unwrap();
    expected.destination_host = "cloud".into();
    let command = format!(
        "group_transfer:prepare:{}",
        serde_json::json!({"session_ids":["one","two"],"destination_host":"cloud","expected":expected})
    );
    let busy = two.lock().await;
    assert!(
        handle_with_gate(&command, &sessions, &state, &gate)
            .await
            .unwrap_err()
            .to_string()
            .contains("busy")
    );
    assert!(
        storage::read_session_lease("one").is_none(),
        "a later busy worker must not leave earlier members fenced"
    );
    assert!(
        one.try_lock().is_ok(),
        "failed reservation must release earlier agents"
    );
    drop(busy);
    handle_with_gate(&command, &sessions, &state, &gate)
        .await
        .unwrap();
    assert_eq!(sessions.read().await.len(), 1);
    assert!(sessions.read().await.contains_key("unrelated"));
    assert!(one.lock().await.ensure_session_lease().is_err());
    assert!(two.lock().await.ensure_session_lease().is_err());
    assert!(unrelated.lock().await.ensure_session_lease().is_ok());
}

#[tokio::test]
async fn admission_waits_for_selected_and_unscoped_drain_without_bypassing_work() {
    use std::time::Duration;
    let gate = crate::runtime_activity::ActivityGate::default();
    let ids = BTreeSet::from(["selected".to_owned()]);
    let _unrelated = gate.try_enter_session("unrelated").unwrap();
    for action in ["inspect", "prepare"] {
        for unscoped in [false, true] {
            let busy = if unscoped {
                gate.try_enter_global().unwrap()
            } else {
                gate.try_enter_session("selected").unwrap()
            };
            let wait = admit_transfer(&gate, &ids, action, Duration::from_secs(1));
            tokio::pin!(wait);
            tokio::select! {
                _ = &mut wait => panic!("admitted before outstanding work drained"),
                _ = tokio::time::sleep(Duration::from_millis(35)) => {}
            }
            drop(busy);
            let fence = wait.await.expect("drained work should admit the transfer");
            assert!(gate.try_enter_session("selected").is_err());
            assert!(gate.try_enter_global().is_err());
            assert!(gate.try_enter_session("unrelated").is_ok());
            drop(fence);
        }
    }
}

#[tokio::test]
async fn admission_timeout_keeps_real_work_busy_and_does_not_leave_a_fence() {
    use std::time::Duration;
    let gate = crate::runtime_activity::ActivityGate::default();
    let ids = BTreeSet::from(["selected".to_owned()]);
    for unscoped in [false, true] {
        let busy = if unscoped {
            gate.try_enter_global().unwrap()
        } else {
            gate.try_enter_session("selected").unwrap()
        };
        for action in [
            "inspect",
            "prepare",
            "abort",
            "reserve",
            "import",
            "check_import",
        ] {
            assert!(
                admit_transfer(&gate, &ids, action, Duration::from_millis(30))
                    .await
                    .is_none()
            );
            assert!(
                gate.try_enter_session("selected").is_ok(),
                "no fence on failed admission"
            );
        }
        drop(busy);
        assert!(
            admit_transfer(&gate, &ids, "inspect", Duration::ZERO)
                .await
                .is_some()
        );
    }
}

#[tokio::test]
async fn scoped_admission_allows_unrelated_turn_but_rejects_any_selected_swarm_callback() {
    let _home = TestHome::new();
    let sessions = agents();
    let state = state();
    let gate = Arc::new(crate::runtime_activity::ActivityGate::default());
    let selected = bundle(
        vec![swarm("selected", &["leader", "worker"])],
        &["leader", "worker"],
    );
    for id in ["leader", "worker"] {
        save_session(id, 1);
        inbound_lease(id, 1);
    }
    import_bundle(&selected, &sessions, &state).await.unwrap();
    for id in ["leader", "worker"] {
        storage::remove_session_lease(id);
    }
    let unrelated = gate.try_enter_session("unrelated").unwrap();
    let inspect = "group_transfer:inspect:{\"session_ids\":[\"worker\"]}";
    let raw = handle_with_gate(inspect, &sessions, &state, &gate)
        .await
        .unwrap()
        .unwrap();
    let mut expected: GroupTransferBundle = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        expected.sessions.len(),
        2,
        "selecting a worker includes its coordinator"
    );
    expected.destination_host = "cloud".into();
    let prepare = format!(
        "group_transfer:prepare:{}",
        serde_json::json!({
            "session_ids": ["worker"], "destination_host": "cloud", "expected": expected,
        })
    );
    // The originating turn has finished. Its detached callback alone must
    // exclude both inspection and prepare of the entire selected swarm.
    let callback_gate = gate.clone();
    let callback = gate
        .spawn_session("leader", async move {
            callback_gate.spawn(std::future::pending::<()>()).unwrap()
        })
        .unwrap()
        .await
        .unwrap();
    for command in [inspect, prepare.as_str()] {
        let error = handle_with_gate(command, &sessions, &state, &gate)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("idle_admission"), "{error:#}");
        assert!(storage::read_session_lease("leader").is_none());
        assert!(storage::read_session_lease("worker").is_none());
    }
    callback.abort();
    let _ = callback.await;
    handle_with_gate(&prepare, &sessions, &state, &gate)
        .await
        .unwrap();
    assert_eq!(
        storage::read_session_lease("leader")
            .unwrap()
            .away_host
            .as_deref(),
        Some("cloud")
    );
    assert_eq!(
        storage::read_session_lease("worker")
            .unwrap()
            .away_host
            .as_deref(),
        Some("cloud")
    );
    assert!(gate.try_idle().is_none(), "unrelated turn remains running");
    drop(unrelated);
}

#[tokio::test]
async fn scoped_bus_callback_reserves_until_dispatch_and_rechecks_ownership_after_fence() {
    let _home = TestHome::new();
    save_session("selected", 0);
    let bus = crate::bus::Bus::new_isolated_for_tests();
    let mut receiver = bus.subscribe_runtime();
    let event = crate::bus::BusEvent::SwarmAwaitCompleted(crate::bus::SwarmAwaitCompleted {
        session_id: "selected".into(),
        completed: true,
        summary: "done".into(),
        notification: "continue".into(),
        notify: true,
        wake: true,
    });
    let gate = crate::runtime_activity::global();
    let selected = BTreeSet::from(["selected".to_string()]);
    bus.publish(event.clone());
    assert!(
        gate.try_idle_sessions(&selected).is_none(),
        "publication reserves before receipt"
    );
    let delivery = receiver.recv().await.unwrap();
    assert!(
        gate.try_idle_sessions(&selected).is_none(),
        "receipt is not dispatch completion"
    );
    let unrelated = gate
        .try_idle_sessions(&BTreeSet::from(["unrelated".into()]))
        .unwrap();
    drop(unrelated);
    drop(delivery);
    let fence = gate.try_idle_sessions(&selected).unwrap();
    // A late publisher is queued, never blocks the synchronous producer, and
    // cannot dispatch while the selected session's transfer fence is held.
    bus.publish(event);
    let delivery = receiver.recv().await.unwrap();
    let mut admission = Box::pin(super::super::background_tasks::admit_runtime_delivery(
        &delivery.event,
    ));
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(10), &mut admission)
            .await
            .is_err()
    );
    inbound_lease("selected", 1);
    drop(fence);
    assert!(
        admission.await.is_none(),
        "inbound/away ownership denies stale source callbacks"
    );
    drop(delivery);
    storage::remove_session_lease("selected");
    assert!(
        super::super::background_tasks::admit_runtime_delivery(
            &crate::bus::BusEvent::SwarmAwaitCompleted(crate::bus::SwarmAwaitCompleted {
                session_id: "selected".into(),
                completed: true,
                summary: "done".into(),
                notification: "continue".into(),
                notify: true,
                wake: true,
            })
        )
        .await
        .is_some()
    );
    let path = storage::session_leases_dir().unwrap().join("selected.json");
    std::fs::write(path, "not-json").unwrap();
    assert!(
        super::super::background_tasks::admit_runtime_delivery(&crate::bus::BusEvent::TodoUpdated(
            crate::bus::TodoEvent {
                session_id: "selected".into(),
                todos: vec![],
            }
        ))
        .await
        .is_none(),
        "malformed ownership must fail closed"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn production_transport_inspect_prepare_abort_with_unrelated_active_session() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let _home = TestHome::new();
    save_session("selected", 0);
    let server = super::super::Server::new_with_name(
        Arc::new(IdleProvider),
        Some("scoped-transfer-test".into()),
    );
    let (client, stream) = tokio::net::UnixStream::pair().unwrap();
    let unrelated = crate::runtime_activity::global()
        .try_enter_session("unrelated")
        .unwrap();
    let handler = tokio::spawn(super::super::debug::handle_debug_client(
        stream,
        server.sessions,
        server.is_processing,
        server.session_id,
        server.provider,
        server.client_connections,
        server.swarm_state.members,
        server.swarm_state.swarms_by_id,
        server.shared_context,
        server.swarm_state.plans,
        server.swarm_state.coordinators,
        server.file_touch,
        server.channel_subscriptions,
        server.channel_subscriptions_by_session,
        server.client_debug_state,
        server.client_debug_response_tx,
        server.debug_jobs,
        server.event_history,
        server.event_counter,
        server.swarm_event_tx,
        server.identity,
        std::time::Instant::now(),
        None,
        None,
        server.shutdown_signals,
        server.soft_interrupt_queues,
    ));
    let (reader, mut writer) = client.into_split();
    let mut reader = BufReader::new(reader);
    let mut expected = None;
    for id in 1..=3 {
        // Reproduce a terminal event reaching the client before the daemon's
        // selected turn/callback reservation has actually drained. Exercise
        // both bare inspect and the server-prefixed prepare route.
        let drain = (id <= 2).then(|| {
            let activity = crate::runtime_activity::global()
                .try_enter_session("selected")
                .unwrap();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                drop(activity);
            })
        });
        let command = match id {
            1 => "group_transfer:inspect:{\"session_ids\":[\"selected\"]}".to_string(),
            2 => format!(
                "server:group_transfer:prepare:{}",
                serde_json::json!({
                    "session_ids": ["selected"], "destination_host": "cloud", "expected": expected,
                })
            ),
            _ => format!(
                "group_transfer:abort:{}",
                serde_json::to_string(&expected).unwrap()
            ),
        };
        let request = serde_json::json!({"type":"debug_command", "id":id, "command":command});
        writer
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let mut line = String::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            reader.read_line(&mut line),
        )
        .await
        .unwrap()
        .unwrap();
        let response: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["type"], "debug_response", "{response}");
        assert_eq!(response["id"], id);
        assert_eq!(response["ok"], true, "{response}");
        if let Some(drain) = drain {
            drain.await.unwrap();
        }
        if id == 1 {
            let mut bundle: GroupTransferBundle =
                serde_json::from_str(response["output"].as_str().unwrap()).unwrap();
            bundle.destination_host = "cloud".into();
            expected = Some(bundle);
        } else if id == 2 {
            assert_eq!(
                storage::read_session_lease("selected")
                    .unwrap()
                    .away_host
                    .as_deref(),
                Some("cloud")
            );
        } else {
            assert!(storage::read_session_lease("selected").is_none());
        }
    }
    drop(unrelated);
    drop(writer);
    drop(reader);
    handler.await.unwrap().unwrap();
}
