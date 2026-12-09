//! Purpose: retain the reload grace regressions outside the oversized test file.
use super::*;

#[tokio::test]
async fn reload_grace_lets_short_tasks_finish_and_redelivers_completion() -> Result<()> {
    let tmp = tempdir()?;
    let manager = BackgroundTaskManager::with_output_dir(tmp.path().to_path_buf());

    let info = manager
        .spawn_with_notify(
            "codemode",
            None,
            "session-reload-grace",
            true,
            true,
            |_output_path| async move {
                sleep(Duration::from_millis(200)).await;
                Ok(TaskResult::completed(Some(0)))
            },
        )
        .await;

    let aborted = manager
        .abort_live_tasks_for_reload_with_grace(Duration::from_secs(5))
        .await;
    assert_eq!(
        aborted, 0,
        "a task finishing within the grace window is not aborted"
    );

    let status = manager
        .status(&info.task_id)
        .await
        .ok_or_else(|| anyhow!("status should exist"))?;
    assert_eq!(status.status, BackgroundTaskStatus::Completed);

    let pending = manager
        .take_reload_pending_completions("session-reload-grace")
        .await;
    assert_eq!(pending.len(), 1, "completion must survive the reload");
    assert_eq!(pending[0].task_id, info.task_id);
    assert_eq!(pending[0].status, BackgroundTaskStatus::Completed);
    Ok(())
}

#[tokio::test]
async fn reload_grace_does_not_wait_for_selfdev_tasks() -> Result<()> {
    let tmp = tempdir()?;
    let manager = BackgroundTaskManager::with_output_dir(tmp.path().to_path_buf());
    manager
        .spawn_with_notify(
            "selfdev-build",
            None,
            "session-reload-selfdev",
            false,
            false,
            |_output_path| async move {
                sleep(Duration::from_secs(60)).await;
                Ok(TaskResult::completed(Some(0)))
            },
        )
        .await;
    let started = std::time::Instant::now();
    assert_eq!(
        manager
            .abort_live_tasks_for_reload_with_grace(Duration::from_secs(30))
            .await,
        1
    );
    assert!(started.elapsed() < Duration::from_secs(10));
    Ok(())
}
