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
    assert!(resumed.state.lock().unwrap().saved.notices[0].contains("worker panicked"));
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
