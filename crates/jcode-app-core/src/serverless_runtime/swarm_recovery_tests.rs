use super::*;
use crate::message::{Message, ToolDefinition};
use crate::provider::EventStream;
use crate::todo::{self, TodoItem};

struct PanicOnFork;

#[async_trait::async_trait]
impl Provider for PanicOnFork {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        unreachable!("a failed fork cannot run inference")
    }

    fn name(&self) -> &str {
        "panic-on-fork"
    }

    fn fork(&self) -> Arc<dyn Provider> {
        panic!("worker setup failed")
    }
}

fn coordinator(room: &Arc<Room>, ctx: &TenantContext) -> Result<Endpoint> {
    Endpoint::coordinator(
        room.clone(),
        ctx.clone(),
        Arc::new(PanicOnFork),
        SoftInterruptQueue::default(),
    )
}

fn start_member(room: &Room, worker: &str) -> Result<()> {
    let mut state = room.state.lock().unwrap();
    state.active.insert(worker.into(), CancellationToken::new());
    state.saved.members.insert(
        worker.into(),
        AgentInfo {
            session_id: worker.into(),
            status: Some("running".into()),
            task_label: Some(worker.into()),
            ..Default::default()
        },
    );
    room.save(&state)
}

#[tokio::test]
async fn setup_panic_releases_capacity_but_never_replays_the_lane() -> Result<()> {
    assert_setup_failure(Duration::ZERO, "worker panicked").await
}

#[tokio::test(start_paused = true)]
async fn expired_launch_releases_capacity_without_starting_or_replaying_the_worker() -> Result<()> {
    assert_setup_failure(Duration::from_secs(3601), "worker timed out").await
}

async fn assert_setup_failure(delay: Duration, expected_report: &str) -> Result<()> {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let dir = tempfile::tempdir()?;
    let ctx = TenantContext::local(dir.path().to_owned());
    let room = Hub::default().room(&ctx, "failed-setup")?;
    let root = room.root.clone();
    let (client, _peer) = tokio::io::duplex(8192);
    let (reader, writer) = tokio::io::split(client);
    let _disconnected =
        remote_exec::attach_named_session_worker_stream(&root, None, None, reader, writer, None)
            .await;
    let task = TodoItem {
        id: "task".into(),
        content: "assigned task".into(),
        status: "pending".into(),
        priority: "high".into(),
        group: Some("setup".into()),
        stage: Some(1),
        lane_owner: Some("worker".into()),
        ..Default::default()
    };
    let lane = todo::stages::lane_id(&task);
    todo::save_todos(&root, &[task])?;
    let endpoint = coordinator(&room, &ctx)?;
    let mut changes = room.rescan.subscribe();
    assert!(!endpoint.dispatch_ready());
    if !delay.is_zero() {
        // Current-thread runtime: advance before the spawned task's first
        // poll. If setup runs, PanicOnFork would report a panic instead.
        tokio::time::advance(delay).await;
    }
    tokio::time::timeout(Duration::from_secs(5), changes.changed()).await??;
    let mut tasks = todo::load_todos(&root)?;
    let worker = tasks[0].assigned_to.clone().context("missing assignment")?;
    assert_eq!(tasks[0].status, "pending");
    assert_eq!(endpoint.statuses()[&worker], "failed");
    assert_eq!(room.limit.available_permits(), 8);
    assert!(room.state.lock().unwrap().active.is_empty());
    drop(endpoint);
    drop(room);

    let resumed = Hub::default().room(&ctx, "failed-setup")?;
    let endpoint = coordinator(&resumed, &ctx)?;
    assert!(!endpoint.dispatch_ready());
    assert_eq!(
        endpoint.statuses(),
        BTreeMap::from([(worker, "failed".into())])
    );
    assert!(resumed.state.lock().unwrap().saved.notices[0].contains(expected_report));
    for status in ["completed", "cancelled"] {
        tasks[0].status = status.into();
        todo::save_todos(&root, &tasks)?;
        let err = endpoint
            .spawn("setup".into(), lane.clone(), "")
            .unwrap_err();
        assert!(err.to_string().contains("no open tasks"));
        assert_eq!(todo::load_todos(&root)?, tasks);
        assert_eq!(endpoint.statuses().len(), 1);
    }
    remote_exec::unregister_session_worker(&root).await;
    Ok(())
}

#[tokio::test]
async fn stop_revokes_the_worker_before_its_future_exits() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ctx = TenantContext::local(dir.path().to_owned());
    let room = Hub::default().room(&ctx, "stopping")?;
    let worker = "gateway-swarm:::stopping";
    let child = Endpoint {
        caller: worker.into(),
        room: room.clone(),
        launch: None,
    };
    start_member(&room, worker)?;
    child.check(worker, false)?;
    coordinator(&room, &ctx)?
        .dispatch(Request::CommStop {
            id: 1,
            session_id: room.root.clone(),
            target_session: worker.into(),
            force: None,
        })
        .await?;
    assert!(child.check(worker, false).is_err());
    Ok(())
}

#[tokio::test]
async fn reconnect_keeps_only_undrained_swarm_notices_even_after_a_cancel() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ctx = TenantContext::local(dir.path().to_owned());
    let room = Hub::default().room(&ctx, "reports")?;
    let old = coordinator(&room, &ctx)?;
    let old_queue = old.launch.as_ref().unwrap().queue.clone();
    start_member(&room, "first")?;
    room.finish("first", "completed", "already consumed".into())?;
    old_queue.lock().unwrap().clear(); // agent's last safe point
    start_member(&room, "second")?;
    room.finish("second", "failed", "late report".into())?;
    deliver(&old_queue, "unrelated background task".into());
    let dm = "DM from sender: repeat";
    old_queue.lock().unwrap().push(SoftInterruptMessage {
        content: dm.into(),
        images: vec![],
        urgent: false,
        source: SoftInterruptSource::User,
        client_id: None,
    });
    {
        let mut state = room.state.lock().unwrap();
        room.notify(&mut state, dm.into());
        room.save(&state)?;
    }

    // The next turn can attach before the old relay's last reference drops.
    let replacement = coordinator(&room, &ctx)?;
    drop(old);
    assert_eq!(old_queue.lock().unwrap().len(), 2);
    {
        let mut state = room.state.lock().unwrap();
        room.notify(&mut state, dm.into());
        room.save(&state)?;
    }
    assert_eq!(
        replacement
            .launch
            .as_ref()
            .unwrap()
            .queue
            .lock()
            .unwrap()
            .len(),
        3
    );
    drop(replacement); // cancelled before its first injection
    drop(room);

    let room = Hub::default().room(&ctx, "reports")?;
    let resumed = coordinator(&room, &ctx)?;
    let pending = std::mem::take(&mut *resumed.launch.as_ref().unwrap().queue.lock().unwrap());
    assert_eq!(pending.len(), 3);
    assert!(pending[0].content.contains("late report"));
    assert_eq!(pending[1].content, dm);
    assert_eq!(pending[2].content, dm);
    drop(resumed);
    drop(room);

    let room = Hub::default().room(&ctx, "reports")?;
    assert!(room.state.lock().unwrap().saved.notices.is_empty());
    Ok(())
}

#[tokio::test]
async fn stale_turns_cannot_dispatch_or_restore_old_tool_activity() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ctx = TenantContext::local(dir.path().to_owned());
    let room = Hub::default().room(&ctx, "activity")?;
    let old = coordinator(&room, &ctx)?;
    start_member(&room, "busy")?;
    let event = crate::bus::ToolEvent {
        session_id: "busy".into(),
        message_id: "msg".into(),
        tool_call_id: "call".into(),
        tool_name: "read".into(),
        status: crate::bus::ToolStatus::Running,
        intent: Some("Reviewing file".into()),
        title: None,
    };
    assert!(old.tool_activity(&event));
    let current = Arc::new(coordinator(&room, &ctx)?);
    assert!(old.check(&room.root, true).is_err());
    assert!(!old.tool_activity(&event));
    assert_eq!(current.statuses()["busy"], "running");
    assert!(current.tool_activity(&event));
    old.clear_activity();
    drop(old);
    assert_eq!(current.statuses()["busy"], "running:Reviewing file");

    let _saving = room.spawn_lock.lock().await;
    let weak = Arc::downgrade(&current);
    current.schedule_lanes();
    tokio::task::yield_now().await;
    drop(current);
    assert!(weak.upgrade().is_none());
    Ok(())
}

fn watch(
    room: &Room,
    ids: &[&str],
    targets: &[&str],
    any: bool,
    timeout: u64,
    wake: bool,
) -> Request {
    Request::CommAwaitMembers {
        id: 1,
        session_id: room.root.clone(),
        session_ids: ids.iter().map(|s| s.to_string()).collect(),
        target_status: targets.iter().map(|s| s.to_string()).collect(),
        mode: Some(if any { "any" } else { "all" }.into()),
        timeout_secs: Some(timeout),
        background: true,
        notify: false,
        wake,
    }
}

fn pending_id(response: ServerEvent) -> String {
    let ServerEvent::CommAwaitMembersResponse {
        completed: false,
        background_started: true,
        summary,
        ..
    } = response
    else {
        panic!("expected background watch")
    };
    summary
        .strip_prefix("Swarm wait ")
        .unwrap()
        .split_once(' ')
        .unwrap()
        .0
        .into()
}

#[tokio::test]
async fn duplicate_wait_preserves_deadline_and_whole_room_wait_includes_late_joiners() -> Result<()>
{
    let dir = tempfile::tempdir()?;
    let ctx = TenantContext::local(dir.path().to_owned());
    let room = Hub::default().room(&ctx, "watch")?;
    let endpoint = coordinator(&room, &ctx)?;
    start_member(&room, "one")?;
    start_member(&room, "two")?;
    let terminal = &["completed", "failed", "stopped"];
    let all = pending_id(
        endpoint
            .dispatch(watch(&room, &[], terminal, false, 60, true))
            .await?,
    );
    let any = pending_id(
        endpoint
            .dispatch(watch(&room, &["two", "one"], terminal, true, 60, false))
            .await?,
    );
    let deadline = || {
        serde_json::to_value(&room.state.lock().unwrap().saved.waits[&any]).unwrap()["deadline_unix_ms"].as_u64().unwrap()
    };
    let original = deadline();
    let retry = watch(
        &room,
        &["one", "one", "two"],
        &["stopped", "failed", "completed"],
        true,
        3600,
        true,
    );
    assert_eq!(pending_id(endpoint.dispatch(retry).await?), any);
    assert_eq!(deadline(), original);
    assert_eq!(room.state.lock().unwrap().saved.waits.len(), 2);
    assert!(
        endpoint
            .dispatch(watch(&room, &["foreign"], terminal, true, 60, true))
            .await
            .is_err()
    );
    start_member(&room, "late")?;
    room.finish("one", "failed", "worker error".into())?;
    room.finish("two", "stopped", String::new())?;
    {
        let state = room.state.lock().unwrap();
        assert_eq!(state.saved.waits.len(), 1);
        assert!(state.saved.waits.contains_key(&all));
        assert!(
            state
                .saved
                .notices
                .contains(&format!("Swarm wait {any} satisfied"))
        );
    }
    room.finish("late", "completed", "done".into())?;
    let response = endpoint
        .dispatch(watch(&room, &[], terminal, false, 60, true))
        .await?;
    let ServerEvent::CommAwaitMembersResponse {
        completed: true,
        background_started: false,
        members,
        ..
    } = response
    else {
        panic!("expected terminal snapshot")
    };
    assert_eq!(members.len(), 3);
    assert!(members.iter().all(|m| m.done));
    assert!(
        members
            .iter()
            .any(|m| m.completion_report.as_deref() == Some("worker error"))
    );
    let state = room.state.lock().unwrap();
    assert!(state.saved.waits.is_empty());
    assert!(
        state
            .saved
            .notices
            .contains(&format!("Swarm wait {all} satisfied"))
    );
    assert_eq!(
        state
            .saved
            .notices
            .iter()
            .filter(|n| n.starts_with("Swarm wait"))
            .count(),
        2
    );
    Ok(())
}

#[tokio::test]
async fn restart_reconciles_terminal_expired_and_legacy_waits_once_before_attach() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ctx = TenantContext::local(dir.path().to_owned());
    let room = Hub::default().room(&ctx, "recovery")?;
    start_member(&room, "worker")?;
    {
        let mut state = room.state.lock().unwrap();
        state.saved.waits = serde_json::from_value(serde_json::json!({
            "legacy": {"ids":["worker"],"targets":["failed"],"any":false,"wake":true},
            "success": {"ids":[],"targets":["completed"],"any":false,"wake":true},
            "expired": {"ids":["worker"],"targets":["failed"],"any":true,"wake":true,"deadline_unix_ms":0},
            "missing": {"ids":["missing"],"targets":["failed"],"any":false,"wake":true},
            "silent": {"ids":[],"targets":["failed"],"any":true,"wake":false}
        }))?;
        room.save(&state)?;
    }
    drop(room);
    let recovered = Hub::default().room(&ctx, "recovery")?;
    let disk: Snapshot = serde_json::from_slice(&ctx.store().read_scoped(&recovered.path)?)?;
    assert!(disk.waits.is_empty());
    assert_eq!(disk.members["worker"].status.as_deref(), Some("failed"));
    assert!(
        disk.members["worker"]
            .latest_completion_report
            .as_deref()
            .unwrap()
            .contains("check work")
    );
    assert_eq!(disk.notices.len(), 5);
    assert!(
        disk.notices
            .contains(&"Swarm wait legacy satisfied".to_string())
    );
    assert!(
        disk.notices
            .contains(&"Swarm wait expired timed out".to_string())
    );
    for key in ["success", "missing"] {
        assert!(
            disk.notices
                .iter()
                .any(|n| n.starts_with(&format!("Swarm wait {key} interrupted")))
        );
    }
    drop(recovered);
    let again = Hub::default().room(&ctx, "recovery")?;
    assert_eq!(again.state.lock().unwrap().saved.notices, disk.notices);
    Ok(())
}

#[tokio::test]
async fn timer_fires_once_without_pin_or_duplicate_on_late_finish() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ctx = TenantContext::local(dir.path().to_owned());
    let hub = Hub::default();
    let room = hub.room(&ctx, "timeout")?;
    let endpoint = coordinator(&room, &ctx)?;
    start_member(&room, "slow")?;
    let wait = |timeout| watch(&room, &["slow"], &["completed"], false, timeout, true);
    assert!(matches!(
        endpoint.dispatch(wait(0)).await?,
        ServerEvent::CommAwaitMembersResponse {
            completed: false,
            background_started: false,
            ..
        }
    ));
    let key = pending_id(endpoint.dispatch(wait(1)).await?);
    assert!(!hub.can_move(&room.root));
    drop(endpoint);
    tokio::time::timeout(Duration::from_secs(5), async {
        while !room.state.lock().unwrap().saved.waits.is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    room.finish("slow", "completed", "too late".into())?;
    assert!(hub.can_move(&room.root));
    drop(room);
    let next = Hub::default().room(&ctx, "timeout")?;
    let state = next.state.lock().unwrap();
    assert_eq!(state.saved.notices.len(), 2);
    assert_eq!(
        state.saved.notices[0],
        format!("Swarm wait {key} timed out")
    );
    Ok(())
}

#[tokio::test]
async fn failed_wait_persistence_never_leaves_a_phantom_watcher() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let ctx = TenantContext::local(dir.path().to_owned());
    let mut room = Hub::default().room(&ctx, "save-error")?;
    start_member(&room, "one")?;
    Arc::get_mut(&mut room).unwrap().path = PathBuf::new(); // rejected by the scoped store
    let endpoint = coordinator(&room, &ctx)?;
    assert!(
        endpoint
            .dispatch(watch(&room, &[], &["completed"], false, 60, true))
            .await
            .is_err()
    );
    assert!(room.state.lock().unwrap().saved.waits.is_empty());
    Ok(())
}
