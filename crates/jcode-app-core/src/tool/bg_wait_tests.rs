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

#[tokio::test(start_paused = true)]
async fn multi_wait_wakes_on_checkpoint_and_cancellation_before_recheck() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let manager = background::BackgroundTaskManager::with_output_dir(dir.path().into());
    let sid = "bg_multi_wait_events";
    let first = manager.spawn("test", sid, |_| std::future::pending()).await;
    let other = manager
        .spawn("test", "other", |_| std::future::pending())
        .await;
    let ids = [first.task_id, other.task_id];
    let max = Duration::from_secs(30);
    let mut wait = std::pin::pin!(wait_many(&manager, sid, &ids, max, true, "all"));
    until_blocking(sid, &mut wait).await;
    let start = Instant::now();
    manager.update_checkpoint(&ids[1], progress()).await?;
    let (reason, tasks) = wait.await?;
    assert_eq!(reason, "progress");
    assert_eq!(tasks[1].progress, Some(progress()));
    assert!(start.elapsed() < Duration::from_secs(1));

    let mut wait = std::pin::pin!(wait_many(&manager, sid, &ids, max, false, "first_failure"));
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
    let task = owner.spawn("test", sid, |_| std::future::pending()).await;
    let mut status = owner.status(&task.task_id).await.unwrap();
    let ids = [task.task_id];
    let start = Instant::now();
    let short = Duration::from_millis(50);
    assert_eq!(
        wait_many(&reader, sid, &ids, short, false, "all").await?.0,
        "timeout"
    );
    assert!((short..Duration::from_millis(100)).contains(&start.elapsed()));

    let mut wait = std::pin::pin!(wait_many(
        &reader,
        sid,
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
    let (tx, mut rx) = broadcast::channel(2);
    let send = |session: &str, id: &str| {
        tx.send(BusEvent::BackgroundTaskProgress(
            BackgroundTaskProgressEvent {
                task_id: id.into(),
                session_id: session.into(),
                tool_name: "test".into(),
                display_name: None,
                progress: progress(),
            },
        ))
        .unwrap();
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

    for _ in 0..3 {
        send(sid, "unrelated");
    }
    let until = Instant::now() + delay;
    wait_for_task_change(&mut rx, &tasks, true, until).await;
    assert!(
        Instant::now() < until,
        "lag must trigger an immediate rescan"
    );
    drop(tx);
    wait_for_task_change(&mut rx, &tasks, true, until).await;
    assert!(Instant::now() >= until, "closed bus must not spin");
    assert!(manager.cancel(&task.task_id).await?);
    Ok(())
}
