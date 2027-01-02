use super::super::{BgTool, ctx};
use super::*;
use crate::bus::{
    BackgroundTaskProgress, BackgroundTaskProgressEvent, BackgroundTaskProgressKind,
    BackgroundTaskProgressSource,
};
use crate::wait_registry;

async fn until_blocking(sid: &str, mut wait: impl Future + Unpin) {
    let mut changes = wait_registry::subscribe_changes();
    while wait_registry::current(sid).is_none() {
        tokio::select! {
            _ = &mut wait => panic!("multi-wait returned before blocking"),
            changed = changes.changed() => changed.unwrap(),
        }
    }
}

fn progress() -> BackgroundTaskProgress {
    BackgroundTaskProgress {
        kind: BackgroundTaskProgressKind::Determinate,
        percent: Some(42.0),
        current: None,
        total: None,
        unit: None,
        message: None,
        eta_seconds: None,
        updated_at: "now".into(),
        source: BackgroundTaskProgressSource::Reported,
    }
}

fn write_status(
    manager: &background::BackgroundTaskManager,
    sid: &str,
    id: &str,
    status: BackgroundTaskStatus,
    error: Option<String>,
) -> Result<()> {
    std::fs::write(
        manager.status_path_for(id),
        serde_json::to_vec(&serde_json::json!({
            "task_id":id, "session_id":sid, "tool_name":"test",
            "started_at":"now", "status":status, "error":error,
        }))?,
    )?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn multi_wait_rejects_disappearing_status_without_masking_unknown() -> Result<()> {
    use crate::tool::{ToolExecutionMode, remote_exec::UnknownToolOutcome};
    use BackgroundTaskStatus::*;
    let dir = tempfile::tempdir()?;
    let manager = background::BackgroundTaskManager::with_output_dir(dir.path().into());
    let sid = "multi-wait::missing";
    let mut agent = ctx(sid);
    agent.execution_mode = ToolExecutionMode::AgentTurn;
    let ids: [String; 2] = ["pending".into(), "other".into()];
    write_status(&manager, sid, &ids[0], Running, None)?;
    write_status(&manager, sid, &ids[1], Completed, None)?;
    let input = serde_json::json!({"action":"wait", "intent":"wait for both",
        "task_ids":ids, "wait_mode":"all", "return_on_progress":false});
    let mut wait = std::pin::pin!(BgTool::execute_with_manager(&manager, input, agent.clone()));
    until_blocking(sid, &mut wait).await;
    std::fs::remove_file(manager.status_path_for(&ids[0]))?;
    assert_eq!(
        wait.await.unwrap_err().to_string(),
        "Task not found: pending"
    );
    assert!(wait_registry::current(sid).is_none());

    let lost = UnknownToolOutcome::new("lost reply").to_string();
    write_status(&manager, sid, &ids[1], Failed, Some(lost))?;
    let error = wait_snapshot(&manager, &agent, &ids).await.unwrap_err();
    assert!(error.is::<UnknownToolOutcome>() && error.to_string().contains(&ids[1]));
    Ok(())
}

#[tokio::test]
async fn first_failure_waits_for_a_failure_or_all_terminal() -> Result<()> {
    use BackgroundTaskStatus::*;
    let dir = tempfile::tempdir()?;
    let manager = background::BackgroundTaskManager::with_output_dir(dir.path().into());
    let sid = "bg_first_failure";
    let ctx = ctx(sid);
    let ids: [String; 2] = ["done".into(), "other".into()];
    let wait = || wait_many(&manager, &ctx, &ids, Duration::ZERO, false, "first_failure");
    write_status(&manager, sid, &ids[0], Completed, None)?;
    write_status(&manager, sid, &ids[1], Running, None)?;
    assert_eq!(wait().await?.0, "timeout");
    write_status(&manager, sid, &ids[1], Completed, None)?;
    assert_eq!(wait().await?.0, "all_finished");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn multi_wait_reviews_long_waits_without_stopping_tasks() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let manager = background::BackgroundTaskManager::with_output_dir(dir.path().into());
    let sid = "bg_multi_wait_review";
    for mode in ["all", "any", "first_failure"] {
        // Non-command tasks have no watchdog to trigger the foreground review.
        let first = manager.spawn("test", sid, |_| std::future::pending()).await;
        let other = manager.spawn("test", sid, |_| std::future::pending()).await;
        let ids = [first.task_id, other.task_id];
        let input = serde_json::json!({
            "action": "wait", "intent": "wait for jobs", "task_ids": ids,
            "wait_mode": mode, "max_wait_seconds": 3600, "return_on_progress": false,
        });
        let start = Instant::now();
        let mut wait = std::pin::pin!(BgTool::execute_with_manager(&manager, input, ctx(sid)));
        until_blocking(sid, &mut wait).await;
        let result = wait.await?;
        assert_eq!(start.elapsed().as_secs(), 300, "{mode}");
        let metadata = result.metadata.unwrap();
        assert_eq!(metadata["wait_reason"], "elapsed_review");
        assert_eq!(metadata["timed_out"], false);
        assert!(result.output.contains("faster approach"));
        assert!(wait_registry::current(sid).is_none());
        for id in &ids {
            assert_eq!(
                manager.status(id).await.unwrap().status,
                BackgroundTaskStatus::Running
            );
            assert!(manager.cancel(id).await?);
        }
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn multi_wait_distinguishes_reviews_and_stalls_for_live_owned_tasks() -> Result<()> {
    use BackgroundTaskStatus::*;
    let dir = tempfile::tempdir()?;
    let manager = background::BackgroundTaskManager::with_output_dir(dir.path().into());
    let sid = "bg_multi_wait_watchdog";
    let owner = "bg_multi_wait_other_owner";
    let ctx = ctx(sid);
    let ids: [String; 2] = ["finishing".into(), "active".into()];
    write_status(&manager, owner, &ids[1], Running, None)?;
    let send = |id: &str, session: &str, elapsed_review: bool| {
        Bus::global().publish(BusEvent::BackgroundTaskStalled(BackgroundTaskStalled {
            task_id: id.into(),
            session_id: session.into(),
            tool_name: "test".into(),
            display_name: None,
            elapsed_review,
            stall_wake_seconds: 30,
            running_secs: 300.0,
            output_tail: String::new(),
            output_file: manager.output_path_for(id),
            notify: true,
            wake: true,
        }));
    };
    for (review, expected) in [(true, "elapsed_review"), (false, "stalled")] {
        write_status(&manager, sid, &ids[0], Running, None)?;
        let max = Duration::from_secs(30);
        let mut wait = std::pin::pin!(wait_many(&manager, &ctx, &ids, max, false, "all"));
        until_blocking(sid, &mut wait).await;
        let start = Instant::now();
        // An event for a now-terminal task or the wrong owner must not win.
        write_status(&manager, sid, &ids[0], Completed, None)?;
        send(&ids[0], sid, !review);
        send(&ids[1], sid, !review);
        send(&ids[1], owner, review);
        let (reason, tasks) = wait.await?;
        assert_eq!(reason, expected);
        assert_eq!(tasks[0].status, Completed);
        assert_eq!(tasks[1].status, Running);
        assert!(start.elapsed() < Duration::from_secs(1));
        assert!(wait_registry::current(sid).is_none());
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn multi_wait_wakes_on_checkpoint_and_cancellation_before_recheck() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let manager = background::BackgroundTaskManager::with_output_dir(dir.path().into());
    let sid = "bg_multi_wait_events";
    let ctx = ctx(sid);
    let first = manager.spawn("test", sid, |_| std::future::pending()).await;
    let other = manager
        .spawn("test", "other", |_| std::future::pending())
        .await;
    let ids = [first.task_id, other.task_id];
    let max = Duration::from_secs(30);
    let mut wait = std::pin::pin!(wait_many(&manager, &ctx, &ids, max, true, "all"));
    until_blocking(sid, &mut wait).await;
    let start = Instant::now();
    manager.update_checkpoint(&ids[1], progress()).await?;
    let (reason, tasks) = wait.await?;
    assert_eq!(reason, "progress");
    assert_eq!(tasks[1].progress, Some(progress()));
    assert!(start.elapsed() < Duration::from_secs(1));

    let mut wait = std::pin::pin!(wait_many(&manager, &ctx, &ids, max, false, "first_failure"));
    until_blocking(sid, &mut wait).await;
    let start = Instant::now();
    assert!(manager.cancel(&ids[1]).await?);
    let (reason, tasks) = wait.await?;
    assert_eq!(reason, "first_failure");
    assert_eq!(tasks[1].status, BackgroundTaskStatus::Failed);
    assert!(start.elapsed() < Duration::from_secs(1));
    assert!(wait_registry::current(sid).is_none());
    assert!(manager.cancel(&ids[0]).await?);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn multi_wait_rechecks_external_status_without_a_signal_and_honors_deadline() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let owner = background::BackgroundTaskManager::with_output_dir(dir.path().into());
    let reader = background::BackgroundTaskManager::with_output_dir(dir.path().into());
    let sid = "bg_multi_wait_external";
    let ctx = ctx(sid);
    let task = owner.spawn("test", sid, |_| std::future::pending()).await;
    let mut status = owner.status(&task.task_id).await.unwrap();
    let ids = [task.task_id];
    let start = Instant::now();
    let short = Duration::from_millis(50);
    assert_eq!(
        wait_many(&reader, &ctx, &ids, short, false, "all").await?.0,
        "timeout"
    );
    assert!((short..Duration::from_millis(100)).contains(&start.elapsed()));

    let mut wait = std::pin::pin!(wait_many(
        &reader,
        &ctx,
        &ids,
        Duration::from_secs(30),
        false,
        "any"
    ));
    until_blocking(sid, &mut wait).await;
    let start = Instant::now();
    status.status = BackgroundTaskStatus::Completed;
    std::fs::write(task.status_file, serde_json::to_vec(&status)?)?;
    assert_eq!(wait.await?.0, "any_finished");
    assert!(start.elapsed() < Duration::from_millis(1100));
    // The saved Completed result belongs to its publisher, so cancel leaves it alone.
    assert!(!owner.cancel(&ids[0]).await?);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn multi_wait_filters_events_and_handles_lag_and_closure() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let manager = background::BackgroundTaskManager::with_output_dir(dir.path().into());
    let sid = "bg_multi_wait_filter";
    let task = manager.spawn("test", sid, |_| std::future::pending()).await;
    let tasks = [manager.status(&task.task_id).await.unwrap()];
    let source = Bus::new_isolated_for_tests();
    let mut rx = source.subscribe();
    let send = |session: &str, id: &str| {
        source.publish(BusEvent::BackgroundTaskProgress(
            BackgroundTaskProgressEvent {
                task_id: id.into(),
                session_id: session.into(),
                tool_name: "test".into(),
                display_name: None,
                progress: progress(),
            },
        ));
    };
    let delay = Duration::from_secs(1);
    send("foreign", &task.task_id);
    send(sid, "unrelated");
    let until = Instant::now() + delay;
    wait_for_task_change(&mut rx, &tasks, true, until).await;
    assert!(Instant::now() >= until);
    send(sid, &task.task_id);
    let until = Instant::now() + delay;
    wait_for_task_change(&mut rx, &tasks, false, until).await;
    assert!(Instant::now() >= until);

    // Overflow the actual 256-slot observer ring.
    for _ in 0..257 {
        send(sid, "unrelated");
    }
    let until = Instant::now() + delay;
    wait_for_task_change(&mut rx, &tasks, true, until).await;
    assert!(
        Instant::now() < until,
        "lag must trigger an immediate rescan"
    );
    drop(source);
    wait_for_task_change(&mut rx, &tasks, true, until).await;
    assert!(Instant::now() >= until, "closed bus must not spin");
    assert!(manager.cancel(&task.task_id).await?);
    Ok(())
}
