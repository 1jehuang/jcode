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

fn coordinator(room: &Arc<Room>, ctx: &TenantContext) -> Endpoint {
    Endpoint {
        caller: room.root.clone(),
        room: room.clone(),
        launch: Some((ctx.clone(), Arc::new(PanicOnFork))),
    }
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
    let endpoint = coordinator(&room, &ctx);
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
    let endpoint = coordinator(&resumed, &ctx);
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
    room.state
        .lock()
        .unwrap()
        .active
        .insert(worker.into(), CancellationToken::new());
    child.check(worker, false)?;
    coordinator(&room, &ctx)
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
