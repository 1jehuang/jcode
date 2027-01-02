use super::*;

#[tokio::test]
async fn abort_live_tasks_for_reload_finalizes_running_tasks() -> Result<()> {
    let tmp = tempdir()?;
    let manager = BackgroundTaskManager::with_output_dir(tmp.path().to_path_buf());

    // A long-running task that would otherwise vanish across an exec reload.
    let info = manager
        .spawn_with_notify(
            "selfdev-build",
            Some("selfdev build".to_string()),
            "session-reload-abort",
            false,
            false,
            |_output_path| async move {
                sleep(Duration::from_secs(60)).await;
                Ok(TaskResult::completed(Some(0)))
            },
        )
        .await;
    assert!(manager.is_live_task(&info.task_id));

    let aborted = manager.abort_live_tasks_for_reload().await;
    assert_eq!(aborted, 1);
    assert!(
        !manager.is_live_task(&info.task_id),
        "live map should be drained"
    );

    let status = manager
        .status(&info.task_id)
        .await
        .ok_or_else(|| anyhow!("status should exist"))?;
    assert_eq!(status.status, BackgroundTaskStatus::Failed);
    let error = status.error.unwrap_or_default();
    assert!(
        error.contains("Interrupted by server reload"),
        "error should explain the reload interruption, got: {error}"
    );
    assert!(status.completed_at.is_some());

    // Idempotent: a second sweep finds nothing.
    assert_eq!(manager.abort_live_tasks_for_reload().await, 0);
    Ok(())
}

#[tokio::test]
async fn hosted_bash_reload_never_redelivers_a_wake_for_a_lost_receipt() -> Result<()> {
    let tmp = tempdir()?;
    let manager = BackgroundTaskManager::with_output_dir(tmp.path().into());
    let session = "tenant::reload";
    for grace in [Duration::ZERO, Duration::from_secs(5)] {
        let (finish, done) = tokio::sync::oneshot::channel();
        let work = tokio::spawn(async move {
            done.await?;
            Err(jcode_tool_types::UnknownToolOutcome::new("lost reply").into())
        });
        let info = manager
            .adopt_with_options("bash", None, session, true, true, work)
            .await;
        // Snapshot the original wake flag before releasing the adopted task.
        let (aborted, _) = tokio::join!(
            biased;
            manager.abort_live_tasks_for_reload_with_grace(grace),
            async {
                if !grace.is_zero() {
                    finish.send(()).unwrap();
                }
            },
        );
        assert_eq!(aborted, if grace.is_zero() { 1 } else { 0 });
        let saved = manager.status(&info.task_id).await.unwrap();
        assert!(saved.outcome_unknown() && saved.notify && !saved.wake);
        let error = saved.error.unwrap();
        if grace.is_zero() {
            assert!(
                error.contains("may still be running on the device")
                    && error.contains("Do not rerun")
            );
        } else {
            assert!(error.contains("lost reply"));
        }
        let pending = manager.take_reload_pending_completions(session).await;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].task_id, info.task_id);
        assert!(pending[0].notify && !pending[0].wake);
        assert_eq!(pending[0].output_preview, error);
    }
    Ok(())
}

#[tokio::test]
async fn abort_live_tasks_for_reload_keeps_naturally_finished_status() -> Result<()> {
    let tmp = tempdir()?;
    let manager = BackgroundTaskManager::with_output_dir(tmp.path().to_path_buf());

    let info = manager
        .spawn_with_notify(
            "bash",
            None,
            "session-reload-finished",
            false,
            false,
            |_output_path| async move { Ok(TaskResult::completed(Some(0))) },
        )
        .await;

    // Let the task finish and write its terminal status.
    for _ in 0..200 {
        let status = manager
            .status(&info.task_id)
            .await
            .ok_or_else(|| anyhow!("status should exist"))?;
        if status.status != BackgroundTaskStatus::Running {
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }

    assert_eq!(
        manager.abort_live_tasks_for_reload().await,
        0,
        "a naturally completed task should not be counted as finalized"
    );

    let status = manager
        .status(&info.task_id)
        .await
        .ok_or_else(|| anyhow!("status should exist"))?;
    assert_eq!(
        status.status,
        BackgroundTaskStatus::Completed,
        "a task that finished before the sweep must keep its real status"
    );
    Ok(())
}

#[tokio::test]
async fn sweep_counts_tasks_and_skips_settled_files() -> Result<()> {
    let tmp = tempdir()?;
    let manager = BackgroundTaskManager::with_output_dir(tmp.path().to_path_buf());
    assert_eq!(manager.sweep().await, 0);

    let handle = tokio::spawn(async move {
        std::future::pending::<()>().await;
        Ok(jcode_tool_types::ToolOutput::new("unreachable"))
    });
    let info = manager.adopt("bash", "session-count", handle).await;
    // Output files and unrelated files in the directory are not tasks.
    std::fs::write(tmp.path().join("notes.txt"), "x")?;

    assert_eq!(manager.sweep().await, manager.list().await.len());
    assert_eq!(manager.sweep().await, 1);
    // A running task is re-examined on every pass.
    assert!(manager.settled.lock().await.is_empty());

    manager.cancel(&info.task_id).await?;
    assert_eq!(manager.sweep().await, 1);
    assert_eq!(
        manager.settled.lock().await.len(),
        1,
        "a finished task must not be read again"
    );

    // Cleaned-up files leave the cache instead of growing it forever.
    std::fs::remove_file(&info.status_file)?;
    assert_eq!(manager.sweep().await, 0);
    assert!(manager.settled.lock().await.is_empty());
    Ok(())
}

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

/// Every server shares the task directory. If another one reported the exit,
/// the waiting session would never hear of it and the child stays a zombie.
#[cfg(unix)]
#[tokio::test]
async fn detached_exit_is_left_to_the_server_that_started_it() -> Result<()> {
    let tmp = tempdir()?;
    let manager = BackgroundTaskManager::with_output_dir(tmp.path().to_path_buf());
    let mut child = std::process::Command::new("true").spawn()?;
    let info = manager.reserve_task_info();
    let started = Utc::now().to_rfc3339();
    manager
        .register_detached_task(&info, "bash", None, "s", child.id(), &started, true, true)
        .await;
    child.wait()?;

    let path = manager.status_path_for(&info.task_id);
    let mut status = manager.read_status_file(&path).await.unwrap();
    assert_eq!(status.owner_pid, Some(std::process::id()));
    // PID 1 stands in for another live server.
    status.owner_pid = Some(1);
    BackgroundTaskManager::write_status_file(&path, &status, None).await;
    manager.sweep().await;
    let seen = manager.status(&info.task_id).await.unwrap();
    assert_eq!(seen.status, BackgroundTaskStatus::Running);

    // Once that server is gone, anyone may report it.
    status.owner_pid = Some(u32::MAX >> 1);
    BackgroundTaskManager::write_status_file(&path, &status, None).await;
    let seen = manager.status(&info.task_id).await.unwrap();
    assert_eq!(seen.status, BackgroundTaskStatus::Failed);
    Ok(())
}
