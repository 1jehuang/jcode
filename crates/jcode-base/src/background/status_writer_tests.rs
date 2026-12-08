use super::BackgroundTaskManager;
use crate::background::{TaskResult, TaskStatusFile};
use crate::bus::BackgroundTaskStatus;
use crate::bus::{Bus, BusEvent};
use anyhow::Result;
use std::time::Duration;
use tempfile::tempdir;

#[test]
fn adopted_task_status_writer_replaces_open_reader() -> Result<()> {
    use std::io::Read;

    let tmp = tempdir()?;
    let path = tmp.path().join("open-reader.status.json");
    let mut status = BackgroundTaskStatus::Running;
    BackgroundTaskManager::persist_status_file(&path, &status)?;
    let mut reader = std::fs::File::open(&path)?;

    status = BackgroundTaskStatus::Completed;
    BackgroundTaskManager::persist_status_file(&path, &status)?;

    let mut original = String::new();
    reader.read_to_string(&mut original)?;
    let original: BackgroundTaskStatus = serde_json::from_str(&original)?;
    assert_eq!(original, BackgroundTaskStatus::Running);
    let current: BackgroundTaskStatus = serde_json::from_slice(&std::fs::read(&path)?)?;
    assert_eq!(current, BackgroundTaskStatus::Completed);
    assert_eq!(std::fs::read_dir(tmp.path())?.count(), 1);
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        assert_eq!(std::fs::metadata(path)?.file_attributes() & 0x100, 0);
    }
    Ok(())
}

#[test]
fn adopted_task_status_writer_cleans_failed_replacement() -> Result<()> {
    let tmp = tempdir()?;
    let path = tmp.path().join("destination");
    std::fs::create_dir(&path)?;
    let status = BackgroundTaskStatus::Running;
    assert!(BackgroundTaskManager::persist_status_file(&path, &status).is_err());
    assert!(path.is_dir());
    assert_eq!(std::fs::read_dir(tmp.path())?.count(), 1);
    Ok(())
}

#[test]
fn cancelled_status_publication_keeps_lock_until_blocking_job_finishes() -> Result<()> {
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::Mutex;

    let tmp = tempdir()?;
    let path = tmp.path().join("cancelled-writer.status.json");
    let initial: crate::background::TaskStatusFile = serde_json::from_value(serde_json::json!({
        "task_id": "cancelled-writer", "tool_name": "bash", "session_id": "status-writer",
        "status": BackgroundTaskStatus::Running, "started_at": chrono::Utc::now().to_rfc3339(),
    }))?;
    BackgroundTaskManager::persist_status_file(&path, &initial)?;
    let original = std::fs::read(&path)?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()?
        .block_on(async {
            // Queue publication behind a blocked filesystem worker, without disk timing.
            let (release, blocked) = std::sync::mpsc::channel();
            let (entered, started) = tokio::sync::oneshot::channel();
            let blocker = tokio::task::spawn_blocking(move || {
                entered.send(()).unwrap();
                blocked.recv_timeout(Duration::from_secs(5))
            });
            started.await?;
            let lock = Arc::new(Mutex::new(()));
            let writer_lock = Arc::clone(&lock);
            let writer_path = path.clone();
            let mut first = initial.clone();
            first.status = BackgroundTaskStatus::Completed;
            let (queued, waiting) = tokio::sync::oneshot::channel();
            let writer = tokio::spawn(async move {
                let guard = Arc::new(writer_lock.lock_owned().await);
                let publication = BackgroundTaskManager::write_status_file(
                    &writer_path,
                    &first,
                    Some(Arc::clone(&guard)),
                );
                tokio::pin!(publication);
                assert!(
                    futures::poll!(&mut publication).is_pending(),
                    "publication must wait for the filesystem worker, not run on Tokio"
                );
                queued.send(()).unwrap();
                publication.await;
            });
            waiting.await?;
            assert_eq!(std::fs::read(&path)?, original);
            writer.abort();
            assert!(writer.await.unwrap_err().is_cancelled());
            assert!(
                lock.try_lock().is_err(),
                "cancelled publication lost its status lock"
            );
            let replacement_lock = Arc::clone(&lock);
            let replacement_path = path.clone();
            let mut terminal = initial.clone();
            terminal.status = BackgroundTaskStatus::Failed;
            let replacement = tokio::spawn(async move {
                let guard = Arc::new(replacement_lock.lock_owned().await);
                BackgroundTaskManager::write_status_file(&replacement_path, &terminal, Some(guard))
                    .await;
            });
            tokio::task::yield_now().await;
            assert!(
                !replacement.is_finished(),
                "newer status passed an unfinished publication"
            );
            release.send(())?;
            blocker.await??;
            tokio::time::timeout(Duration::from_secs(5), replacement).await??;
            let status: crate::background::TaskStatusFile =
                serde_json::from_slice(&std::fs::read(&path)?)?;
            assert_eq!(status.status, BackgroundTaskStatus::Failed);
            assert!(lock.try_lock().is_ok());
            assert_eq!(std::fs::read_dir(tmp.path())?.count(), 1);
            Ok::<_, anyhow::Error>(())
        })
}

fn cancelled_registration(adopt: bool) -> Result<()> {
    use std::{sync::Arc, time::Duration};
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()?;
    runtime.block_on(async {
        let tmp = tempdir()?;
        let manager = Arc::new(BackgroundTaskManager::with_output_dir(tmp.path().into()));
        let (release, blocked) = std::sync::mpsc::channel();
        let (entered, started) = tokio::sync::oneshot::channel();
        let blocker = tokio::task::spawn_blocking(move || {
            entered.send(()).unwrap();
            blocked.recv_timeout(Duration::from_secs(5))
        });
        started.await?;
        {
            let registration = async {
                if adopt {
                    let work = tokio::spawn(std::future::pending::<
                        Result<jcode_tool_types::ToolOutput>,
                    >());
                    manager
                        .adopt("registration-test", "cancelled-adoption", work)
                        .await
                } else {
                    manager
                        .spawn("registration-test", "cancelled-spawn", |_| {
                            std::future::pending()
                        })
                        .await
                }
            };
            tokio::pin!(registration);
            assert!(futures::poll!(&mut registration).is_pending());
            tokio::task::yield_now().await;
        }
        release.send(())?;
        blocker.await??;
        tokio::task::spawn_blocking(|| ()).await?;
        let path = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(path) = std::fs::read_dir(tmp.path())
                    .unwrap()
                    .filter_map(|entry| {
                        let path = entry.ok()?.path();
                        path.to_string_lossy()
                            .ends_with(".status.json")
                            .then_some(path)
                    })
                    .next()
                {
                    break path;
                }
                tokio::task::yield_now().await;
            }
        })
        .await?;
        let status: crate::background::TaskStatusFile =
            serde_json::from_slice(&std::fs::read(&path)?)?;
        assert!(
            status.status != BackgroundTaskStatus::Running || manager.is_live_task(&status.task_id),
            "cancelled registration left an unowned Running snapshot"
        );
        if manager.is_live_task(&status.task_id) {
            assert!(manager.cancel(&status.task_id).await?);
        }
        let final_status: crate::background::TaskStatusFile =
            serde_json::from_slice(&std::fs::read(path)?)?;
        assert_ne!(final_status.status, BackgroundTaskStatus::Running);
        Ok::<_, anyhow::Error>(())
    })
}

#[test]
fn cancelled_spawn_registration_cannot_leave_unowned_running_status() -> Result<()> {
    cancelled_registration(false)
}

#[test]
fn cancelled_adoption_registration_cannot_leave_unowned_running_status() -> Result<()> {
    cancelled_registration(true)
}

#[test]
fn explicit_cancel_waits_for_initial_publication_before_finishing_status() -> Result<()> {
    use std::{sync::Arc, time::Duration};
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()?
        .block_on(async {
            let tmp = tempdir()?;
            let manager = Arc::new(BackgroundTaskManager::with_output_dir(tmp.path().into()));
            let (release, blocked) = std::sync::mpsc::channel();
            let (entered, started) = tokio::sync::oneshot::channel();
            let blocker = tokio::task::spawn_blocking(move || {
                entered.send(()).unwrap();
                blocked.recv_timeout(Duration::from_secs(5))
            });
            started.await?;
            let registration = manager.spawn("registration-test", "explicit-stop", |_| {
                std::future::pending()
            });
            tokio::pin!(registration);
            assert!(futures::poll!(&mut registration).is_pending());
            tokio::task::yield_now().await;
            let id = manager
                .tasks
                .read()
                .await
                .keys()
                .next()
                .cloned()
                .expect("registration must have a cancellable owner before publication");
            let cancellation = manager.cancel(&id);
            tokio::pin!(cancellation);
            assert!(futures::poll!(&mut cancellation).is_pending());
            tokio::task::yield_now().await;
            assert!(
                manager.progress_updates.try_lock().is_err(),
                "initial writer lost serialization"
            );
            release.send(())?;
            blocker.await??;
            assert!(cancellation.await?);
            tokio::task::spawn_blocking(|| ()).await?;
            let status = manager.status(&id).await.unwrap();
            assert_eq!(status.status, BackgroundTaskStatus::Failed);
            assert_eq!(status.error.as_deref(), Some("Cancelled by user"));
            assert!(!manager.is_live_task(&id));
            Ok::<_, anyhow::Error>(())
        })
}

#[tokio::test]
async fn adopted_task_completion_replaces_status_without_mutating_an_open_reader() -> Result<()> {
    use std::io::Read;

    for adopted in [false, true] {
        let tmp = tempdir()?;
        let manager = BackgroundTaskManager::with_output_dir(tmp.path().to_path_buf());
        let mut events = Bus::global().subscribe();
        let (finish_tx, finish_rx) = tokio::sync::oneshot::channel();
        let info = if adopted {
            let handle = tokio::spawn(async move {
                finish_rx.await?;
                Ok(jcode_tool_types::ToolOutput::new("done"))
            });
            manager.adopt("bash", "status-reader", handle).await
        } else {
            manager
                .spawn("bash", "status-reader", |_| async move {
                    finish_rx.await?;
                    Ok(TaskResult::completed(Some(0)))
                })
                .await
        };

        // Hold a reader open across completion, without relying on disk timing.
        let mut reader = std::fs::File::open(&info.status_file)?;
        finish_tx.send(()).unwrap();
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

        let mut snapshot = String::new();
        reader.read_to_string(&mut snapshot)?;
        let prior: TaskStatusFile = serde_json::from_str(&snapshot)?;
        assert_eq!(prior.status, BackgroundTaskStatus::Running);
        assert_eq!(
            manager.status(&info.task_id).await.unwrap().status,
            BackgroundTaskStatus::Completed
        );
    }
    Ok(())
}

#[test]
fn status_writes_buffer_bytes_and_name_temps_for_cleanup() -> Result<()> {
    struct InspectTemporary<'a>(&'a std::path::Path);
    impl serde::Serialize for InspectTemporary<'_> {
        fn serialize<S: serde::Serializer>(
            &self,
            serializer: S,
        ) -> std::result::Result<S::Ok, S::Error> {
            let result = serde::Serialize::serialize("buffered snapshot", serializer)?;
            let entries: Vec<_> = std::fs::read_dir(self.0).unwrap().collect();
            assert_eq!(entries.len(), 1);
            let temporary = entries[0].as_ref().unwrap();
            assert_eq!(temporary.path().extension().unwrap(), "tmp");
            assert_eq!(temporary.metadata().unwrap().len(), 0);
            Ok(result)
        }
    }

    let tmp = tempdir()?;
    let path = tmp.path().join("task.status.json");
    BackgroundTaskManager::persist_status_file(&path, &InspectTemporary(tmp.path()))?;
    assert_eq!(std::fs::read_to_string(&path)?, "\"buffered snapshot\"");
    assert_eq!(std::fs::read_dir(tmp.path())?.count(), 1);
    Ok(())
}
