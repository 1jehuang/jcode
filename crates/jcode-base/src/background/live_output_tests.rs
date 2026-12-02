use super::*;

#[tokio::test]
async fn first_live_source_is_stable_and_late_attachment_cannot_replace_the_result() {
    let directory = tempfile::tempdir().unwrap();
    let manager = BackgroundTaskManager::with_output_dir(directory.path().to_owned());
    let (release, wait) = tokio::sync::oneshot::channel();
    let work = tokio::spawn(async move {
        wait.await.unwrap();
        Ok(jcode_tool_types::ToolOutput::new("final-result"))
    });
    let task = manager.adopt("bash", "live-test", work).await;
    let first = directory.path().join("first.output");
    let second = directory.path().join("second.output");
    std::fs::write(&first, "first").unwrap();
    std::fs::write(&second, "second").unwrap();
    manager
        .attach_running_output(&task.task_id, &first)
        .await
        .unwrap();
    manager
        .attach_running_output(&task.task_id, &second)
        .await
        .unwrap();
    std::fs::write(&first, "first-live").unwrap();
    assert_eq!(manager.output(&task.task_id).await.unwrap(), "first-live");
    let preview = manager
        .cleanup_filtered(0, &std::collections::HashSet::new(), true)
        .await
        .unwrap();
    assert!(preview.skipped_running_files >= 2);
    manager.cleanup(0).await.unwrap();
    assert_eq!(std::fs::read_to_string(&first).unwrap(), "first-live");
    assert_eq!(std::fs::read_to_string(&second).unwrap(), "second");
    release.send(()).unwrap();
    manager
        .wait(&task.task_id, std::time::Duration::from_secs(5), false)
        .await
        .unwrap();
    manager
        .attach_running_output(&task.task_id, &second)
        .await
        .unwrap();
    std::fs::write(&first, "late-write").unwrap();
    assert_eq!(manager.output(&task.task_id).await.unwrap(), "final-result");
    manager.cleanup(0).await.unwrap();
    assert!(!first.exists(), "completed task retained its live source");
}

#[cfg(unix)]
#[tokio::test]
async fn invalid_live_sources_preserve_the_output_and_allow_a_valid_retry() {
    let directory = tempfile::tempdir().unwrap();
    let manager = BackgroundTaskManager::with_output_dir(directory.path().to_owned());
    let work = tokio::spawn(std::future::pending::<Result<jcode_tool_types::ToolOutput>>());
    let task = manager.adopt("bash", "invalid-output", work).await;
    std::fs::write(&task.output_file, "keep-placeholder").unwrap();
    let source = directory.path().join("source.output");
    let symlink = directory.path().join("symlink.output");
    assert!(
        manager
            .attach_running_output(&task.task_id, &source)
            .await
            .is_err()
    );
    std::fs::write(&source, "live").unwrap();
    std::os::unix::fs::symlink(&source, &symlink).unwrap();
    assert!(
        manager
            .attach_running_output(&task.task_id, &symlink)
            .await
            .is_err()
    );
    assert_eq!(
        manager.output(&task.task_id).await.unwrap(),
        "keep-placeholder"
    );
    manager
        .attach_running_output(&task.task_id, &source)
        .await
        .unwrap();
    assert_eq!(manager.output(&task.task_id).await.unwrap(), "live");
    manager.cancel(&task.task_id).await.unwrap();
}

#[tokio::test]
async fn cleanup_keeps_an_actual_fresh_link_to_old_shell_output() {
    let directory = tempfile::tempdir().unwrap();
    let manager = BackgroundTaskManager::with_output_dir(directory.path().to_owned());
    let source = directory.path().join("old.output");
    std::fs::write(&source, "old-but-running").unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&source)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(7200))
        .unwrap();
    let replacement = link_replacement(&source).unwrap();
    manager.cleanup(0).await.unwrap();
    assert!(replacement.path().exists());
    assert_eq!(
        std::fs::read_to_string(replacement.path()).unwrap(),
        "old-but-running"
    );
}

#[test]
fn cancelled_output_write_keeps_serialization_until_its_queued_worker_commits() {
    use std::future::Future;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("output");
        std::fs::write(&path, "old").unwrap();
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        let guard = Arc::new(lock.clone().lock_owned().await);
        let (unblock, blocked) = std::sync::mpsc::channel::<()>();
        let (entered, ready) = tokio::sync::oneshot::channel();
        let blocker = tokio::task::spawn_blocking(move || {
            entered.send(()).unwrap();
            let _ = blocked.recv();
        });
        ready.await.unwrap();
        let target = path.clone();
        let (queued, acknowledged) = tokio::sync::oneshot::channel();
        let writer = tokio::spawn(async move {
            let write = BackgroundTaskManager::write_output_file(
                &target,
                Arc::new("replacement".into()),
                guard,
            );
            tokio::pin!(write);
            // Its first await is the queued blocking worker; that worker cannot run yet.
            std::future::poll_fn(|cx| {
                assert!(write.as_mut().poll(cx).is_pending());
                std::task::Poll::Ready(())
            })
            .await;
            queued.send(()).unwrap();
            write.await;
        });
        acknowledged.await.unwrap();
        writer.abort();
        assert!(writer.await.unwrap_err().is_cancelled());
        let retained = lock.try_lock().is_err();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "old");
        unblock.send(()).unwrap();
        blocker.await.unwrap();
        let _released = tokio::time::timeout(std::time::Duration::from_secs(3), lock.lock())
            .await
            .unwrap();
        assert!(
            retained,
            "cancelling the caller released the queued writer's serialization"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "replacement");
    });
}
