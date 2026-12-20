use super::*;
use anyhow::anyhow;
use tempfile::tempdir;

fn completion(session_id: &str) -> BackgroundTaskCompleted {
    BackgroundTaskCompleted {
        task_id: format!("task-{session_id}"),
        tool_name: "bash".into(),
        display_name: None,
        session_id: session_id.into(),
        status: BackgroundTaskStatus::Failed,
        exit_code: None,
        output_preview: "Interrupted".into(),
        output_file: PathBuf::from("task.output"),
        duration_secs: 1.0,
        notify: true,
        wake: false,
    }
}

#[tokio::test]
async fn corrupt_reload_completions_are_preserved_for_recovery() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let manager = BackgroundTaskManager::with_output_dir(dir.path().into());
    let path = dir.path().join("reload-pending-completions.json");
    tokio::fs::write(&path, b"{not valid json").await?;
    assert!(read_pending_completions(&path).await.is_err());
    assert!(
        manager
            .take_reload_pending_completions("one")
            .await
            .is_empty()
    );
    assert_eq!(tokio::fs::read(&path).await?, b"{not valid json");
    Ok(())
}

#[tokio::test]
async fn reload_completion_reads_distinguish_absent_and_unreadable_files() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("pending.json");
    assert!(read_pending_completions(&path).await?.is_empty());
    tokio::fs::create_dir(&path).await?;
    assert!(read_pending_completions(&path).await.is_err());
    Ok(())
}

#[tokio::test]
async fn draining_reload_completions_preserves_other_sessions() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let manager = BackgroundTaskManager::with_output_dir(dir.path().into());
    let path = dir.path().join("reload-pending-completions.json");
    crate::storage::write_json(&path, &vec![completion("one"), completion("two")])?;
    assert!(
        manager
            .take_reload_pending_completions("unknown")
            .await
            .is_empty()
    );
    assert_eq!(read_pending_completions(&path).await?.len(), 2);
    let matched = manager.take_reload_pending_completions("one").await;
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0].session_id, "one");
    let remaining = read_pending_completions(&path).await?;
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].session_id, "two");
    assert_eq!(
        manager.take_reload_pending_completions("two").await.len(),
        1
    );
    assert!(!path.exists());
    Ok(())
}

#[test]
fn reload_preserves_completion_queued_before_owner_cancellation() -> Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()?
        .block_on(async {
            for terminal in [
                BackgroundTaskStatus::Completed,
                BackgroundTaskStatus::Failed
            ] {
                let dir = tempfile::tempdir()?;
                let manager =
                    std::sync::Arc::new(BackgroundTaskManager::with_output_dir(dir.path().into()));
                let mut events = Bus::global().subscribe();
                let info = manager
                    .spawn_with_notify(
                        "reload-publication-test",
                        None,
                        "queued-completion",
                        true,
                        true,
                        |_| std::future::pending(),
                    )
                    .await;
                std::fs::write(&info.output_file, "real completion output")?;
                let mut final_status = manager.status(&info.task_id).await.unwrap();
                final_status.status = terminal.clone();
                final_status.exit_code = Some(if terminal == BackgroundTaskStatus::Completed {
                    0
                } else {
                    23
                });
                final_status.error =
                    (terminal == BackgroundTaskStatus::Failed).then(|| "real failure".into());
                final_status.completed_at = Some(chrono::Utc::now().to_rfc3339());
                final_status.duration_secs = Some(1.25);

                let (release, blocked) = std::sync::mpsc::channel();
                let (entered, started) = tokio::sync::oneshot::channel();
                let blocker = tokio::task::spawn_blocking(move || {
                    entered.send(()).unwrap();
                    blocked.recv_timeout(Duration::from_secs(5))
                });
                started.await?;
                let (queued, waiting) = tokio::sync::oneshot::channel();
                let owner_manager = std::sync::Arc::clone(&manager);
                let owner_path = info.status_file.clone();
                let owner_status = final_status.clone();
                let owner = tokio::spawn(async move {
                    let guard = std::sync::Arc::new(
                        owner_manager.progress_updates.clone().lock_owned().await
                    );
                    let publication = BackgroundTaskManager::write_status_file(
                        &owner_path,
                        &owner_status,
                        Some(guard),
                    );
                    tokio::pin!(publication);
                    assert!(futures::poll!(&mut publication).is_pending());
                    queued.send(()).unwrap();
                    publication.await;
                    panic!("reload should abort this completion owner before delivery");
                });
                let old = std::mem::replace(
                    &mut manager
                        .tasks
                        .write()
                        .await
                        .get_mut(&info.task_id)
                        .unwrap()
                        .handle,
                    owner,
                );
                old.abort();
                let _ = old.await;
                waiting.await?;
                let reload = manager.abort_live_tasks_for_reload();
                tokio::pin!(reload);
                assert!(futures::poll!(&mut reload).is_pending());
                tokio::task::yield_now().await;
                release.send(())?;
                blocker.await??;
                assert_eq!(reload.await, 0, "keep the real terminal result");
                let pending = manager
                    .take_reload_pending_completions("queued-completion")
                    .await;
                assert_eq!(
                    pending.len(),
                    1,
                    "reload lost an undelivered terminal result"
                );
                assert_eq!(pending[0].task_id, info.task_id);
                assert_eq!(pending[0].status, terminal);
                assert_eq!(pending[0].exit_code, final_status.exit_code);
                assert_eq!(pending[0].duration_secs, 1.25);
                // A failed preview leads with its cause (see preview.rs).
                assert_eq!(
                    pending[0].output_preview,
                    final_status.completion_preview("real completion output".into())
                );
                assert!(pending[0].notify && pending[0].wake);
                assert!(
                    manager
                        .take_reload_pending_completions("queued-completion")
                        .await
                        .is_empty()
                );
                while let Ok(event) = events.try_recv() {
                    assert!(
                        !matches!(event, BusEvent::BackgroundTaskCompleted(c) if c.task_id == info.task_id)
                    );
                }
            }
            Ok::<_, anyhow::Error>(())
        })
}

#[tokio::test]
async fn reload_does_not_repeat_an_already_published_completion() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let manager = BackgroundTaskManager::with_output_dir(dir.path().into());
    let mut events = Bus::global().subscribe();
    let info = manager
        .spawn_with_notify(
            "reload-delivered-test",
            None,
            "already-delivered",
            true,
            true,
            |_| async { Ok(TaskResult::completed(Some(0))) },
        )
        .await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(BusEvent::BackgroundTaskCompleted(event)) = events.recv().await
                && event.task_id == info.task_id
            {
                break;
            }
        }
    })
    .await?;
    assert_eq!(manager.abort_live_tasks_for_reload().await, 0);
    assert!(
        manager
            .take_reload_pending_completions("already-delivered")
            .await
            .is_empty()
    );
    Ok(())
}

use tokio::time::sleep;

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
