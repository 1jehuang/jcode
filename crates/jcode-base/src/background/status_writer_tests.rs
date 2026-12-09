use super::BackgroundTaskManager;
use crate::background::{TaskResult, TaskStatusFile, tests::running_status_fixture};
use crate::bus::BackgroundTaskStatus;
use crate::bus::{Bus, BusEvent};
use anyhow::Result;
use tempfile::tempdir;
use tokio::time::Duration;

#[cfg(unix)]
#[test]
fn reaped_detached_exit_survives_concurrent_status_reads() -> Result<()> {
    use crate::{
        background::TaskStatusFile,
        bus::{Bus, BusEvent},
    };
    use std::{io::Write, process::Stdio, sync::Arc, time::Duration};

    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(8)
        .build()?
        .block_on(async {
            let tmp = tempdir()?;
            let manager = Arc::new(BackgroundTaskManager::with_output_dir(tmp.path().into()));
            let info = manager.reserve_task_info();
            assert!(jcode_env::command("mkfifo").arg(&info.output_file).status()?.success());
            let mut child = jcode_env::command("/bin/sh").args(["-c", "exit 7"])
                .stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
            let result: Result<()> = async {
                let pid = child.id();
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                loop {
                    let state = jcode_env::command("ps").args(["-p", &pid.to_string(), "-o", "stat="]).output()?;
                    if String::from_utf8_lossy(&state.stdout).trim_start().starts_with('Z') {
                        break;
                    }
                    anyhow::ensure!(std::time::Instant::now() < deadline, "private child did not exit");
                    tokio::task::yield_now().await;
                }
                let running: TaskStatusFile = serde_json::from_value(serde_json::json!({
                    "task_id": info.task_id, "tool_name": "bash", "session_id": "reaped-output",
                    "status": BackgroundTaskStatus::Running, "started_at": chrono::Utc::now().to_rfc3339(),
                    "detached": true, "pid": pid, "notify": true, "wake": true,
                }))?;
                BackgroundTaskManager::persist_status_file(&info.status_file, &running)?;
                let (release, blocked) = std::sync::mpsc::channel();
                let (entered, started) = tokio::sync::oneshot::channel();
                let output_file = info.output_file.clone();
                let writer = tokio::task::spawn_blocking(move || -> Result<()> {
                    let mut file = std::fs::OpenOptions::new().write(true).open(output_file)?;
                    let _ = entered.send(());
                    blocked.recv_timeout(Duration::from_secs(5))?;
                    file.write_all(b"first reader output without an exit marker")?;
                    Ok(())
                });
                let mut events = Bus::global().subscribe();
                let reader_manager = Arc::clone(&manager);
                let task_id = info.task_id.clone();
                let first = tokio::spawn(async move { reader_manager.status(&task_id).await });
                tokio::time::timeout(Duration::from_secs(5), started).await??;
                std::fs::remove_file(&info.output_file)?;
                std::fs::write(&info.output_file, "second reader output without an exit marker")?;
                let second = tokio::time::timeout(Duration::from_secs(1), manager.status(&info.task_id)).await;
                release.send(())?;
                writer.await??;
                let first = first.await?.unwrap();
                let second = second?.unwrap();
                let saved: TaskStatusFile = serde_json::from_slice(&std::fs::read(&info.status_file)?)?;
                assert_eq!(second.exit_code, Some(7), "concurrent reader lost the reaped exit code");
                assert_eq!(first.exit_code, Some(7));
                assert_eq!(saved.exit_code, Some(7));
                let completions: Vec<_> = std::iter::from_fn(|| events.try_recv().ok())
                    .filter_map(|event| match event {
                        BusEvent::BackgroundTaskCompleted(c) if c.task_id == info.task_id => Some(c),
                        _ => None,
                    }).collect();
                assert_eq!(completions.len(), 1);
                assert_eq!(completions[0].exit_code, Some(7));
                Ok(())
            }.await;
            if let Err(error) = child.wait() {
                assert_eq!(error.raw_os_error(), Some(libc::ECHILD));
            }
            result
        })
}

#[cfg(unix)]
fn check_status_output_read_keeps_other_tasks_responsive(detached: bool) -> Result<()> {
    use crate::{
        background::{TaskResult, TaskStatusFile},
        bus::{Bus, BusEvent},
    };
    use std::{io::Write, sync::Arc, time::Duration};

    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(8)
        .build()?
        .block_on(async {
            for change in ["delivery", "terminal", "replacement", "removed"] {
                let tmp = tempdir()?;
                let manager = Arc::new(BackgroundTaskManager::with_output_dir(tmp.path().into()));
                let info = manager.reserve_task_info();
                let running: TaskStatusFile = serde_json::from_value(serde_json::json!({
                    "task_id": info.task_id, "tool_name": "bash", "session_id": "slow-output",
                    "status": BackgroundTaskStatus::Running, "started_at": chrono::Utc::now().to_rfc3339(),
                    "detached": detached, "pid": if detached { Some(100_000_000) } else { None },
                    "owner_pid": std::process::id(), "owner_instance": "previous-process-image",
                    "notify": false, "wake": false,
                }))?;
                assert!(!crate::platform::is_process_running(100_000_000));
                BackgroundTaskManager::persist_status_file(&info.status_file, &running)?;
                assert!(jcode_env::command("mkfifo").arg(&info.output_file).status()?.success());
                let other = manager.spawn_with_notify("bash", None, "other-session", false, false, |_| async {
                    std::future::pending::<()>().await;
                    Ok(TaskResult::completed(Some(0)))
                }).await;
                let output = format!("slow output\n{}0 ---\n", crate::background::model::EXIT_MARKER_PREFIX);
                let (release, blocked) = std::sync::mpsc::channel();
                let (entered, started) = tokio::sync::oneshot::channel();
                let output_file = info.output_file.clone();
                let bytes = output.clone();
                let writer = tokio::task::spawn_blocking(move || -> Result<()> {
                    let mut file = std::fs::OpenOptions::new().write(true).open(output_file)?;
                    let _ = entered.send(());
                    blocked.recv_timeout(Duration::from_secs(5))?;
                    file.write_all(bytes.as_bytes())?;
                    Ok(())
                });
                let reader_manager = Arc::clone(&manager);
                let task_id = info.task_id.clone();
                let reader = tokio::spawn(async move { reader_manager.status(&task_id).await });
                tokio::time::timeout(Duration::from_secs(5), started).await??;
                let mut events = Bus::global().subscribe();
                let responsive = tokio::time::timeout(Duration::from_secs(1), async {
                    anyhow::ensure!(manager.status(&other.task_id).await.is_some(), "other status missing");
                    anyhow::ensure!(manager.update_delivery(&info.task_id, true, true).await?.is_some(), "delivery update refused");
                    let registered = manager.spawn_with_notify("bash", None, "new-session", false, false, |_| async {
                        std::future::pending::<()>().await;
                        Ok(TaskResult::completed(Some(0)))
                    }).await;
                    anyhow::ensure!(manager.cancel(&registered.task_id).await?, "new task did not register");
                    Ok::<_, anyhow::Error>(())
                }).await;
                let mut before = None;
                if matches!(responsive, Ok(Ok(()))) && change != "delivery" {
                    let _guard = manager.progress_updates.lock().await;
                    if change == "removed" {
                        std::fs::remove_file(&info.status_file)?;
                    } else {
                        let mut latest: TaskStatusFile = serde_json::from_slice(&std::fs::read(&info.status_file)?)?;
                        if change == "terminal" {
                            latest.status = BackgroundTaskStatus::Completed;
                            latest.exit_code = Some(77);
                            latest.completed_at = Some(chrono::Utc::now().to_rfc3339());
                        } else {
                            latest.owner_instance = Some(crate::background::model::process_instance_token().into());
                            latest.pid = Some(std::process::id());
                        }
                        BackgroundTaskManager::persist_status_file(&info.status_file, &latest)?;
                        before = Some(std::fs::read(&info.status_file)?);
                    }
                }
                release.send(())?;
                writer.await??;
                let observed = reader.await?.unwrap();
                anyhow::ensure!(manager.cancel(&other.task_id).await?, "other live task could not finish");
                anyhow::ensure!(responsive.is_ok(), "slow output read blocked another session's status/registration");
                responsive??;
                if change == "removed" {
                    assert!(!info.status_file.exists(), "stale output read recreated a deleted task");
                } else if let Some(before) = before {
                    assert_eq!(std::fs::read(&info.status_file)?, before, "stale output read overwrote a newer result or owner");
                } else {
                    let saved: TaskStatusFile = serde_json::from_slice(&std::fs::read(&info.status_file)?)?;
                    assert_eq!(observed.status, saved.status);
                    assert_ne!(saved.status, BackgroundTaskStatus::Running);
                    assert_eq!(saved.exit_code, detached.then_some(0));
                    assert!(saved.notify && saved.wake, "output read lost newer delivery flags");
                }
                let completions: Vec<_> = std::iter::from_fn(|| events.try_recv().ok())
                    .filter_map(|event| match event {
                        BusEvent::BackgroundTaskCompleted(c) if c.task_id == info.task_id => Some(c),
                        _ => None,
                    }).collect();
                if change == "delivery" {
                    assert_eq!(completions.len(), 1, "completion must have exactly one publisher");
                    assert_eq!(completions[0].output_preview, output);
                    assert!(completions[0].notify && completions[0].wake);
                } else {
                    assert!(completions.is_empty(), "stale output read published a completion");
                }
            }
            Ok::<_, anyhow::Error>(())
        })
}

#[cfg(unix)]
#[test]
fn detached_status_output_read_keeps_other_tasks_responsive() -> Result<()> {
    check_status_output_read_keeps_other_tasks_responsive(true)
}

#[cfg(unix)]
#[test]
fn orphan_status_output_read_keeps_other_tasks_responsive() -> Result<()> {
    check_status_output_read_keeps_other_tasks_responsive(false)
}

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

#[cfg(unix)]
#[tokio::test]
async fn cancellation_preserves_finished_result_while_output_is_being_read() -> Result<()> {
    use crate::background::TaskResult;
    use crate::bus::{Bus, BusEvent};
    use std::{io::Write, time::Duration};

    for result in [
        TaskResult::completed(Some(0)),
        TaskResult::failed(Some(7), "original tool failure"),
        TaskResult::superseded(Some(9), "original supersession"),
    ] {
        let tmp = tempdir()?;
        let manager = BackgroundTaskManager::with_output_dir(tmp.path().into());
        let mut events = Bus::global().subscribe();
        let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
        let info = manager
            .spawn_with_notify(
                "finished-cancel",
                None,
                "finished-cancel",
                true,
                true,
                |output| async move {
                    anyhow::ensure!(
                        jcode_env::command("mkfifo")
                            .args(["-m", "600"])
                            .arg(output)
                            .status()?
                            .success(),
                        "create test FIFO"
                    );
                    let _ = ready_tx.send(());
                    Ok(result)
                },
            )
            .await;
        ready_rx.await?;
        let saved = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(status) = manager.status(&info.task_id).await
                    && status.status != BackgroundTaskStatus::Running
                {
                    break status;
                }
                tokio::task::yield_now().await;
            }
        })
        .await?;
        let output = info.output_file.clone();
        // Pair with the real completion read, then keep it waiting for EOF.
        let mut writer = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::task::spawn_blocking(move || {
                std::fs::OpenOptions::new().write(true).open(output)
            }),
        )
        .await???;
        let before = tokio::fs::read(&info.status_file).await?;
        let cancelled =
            tokio::time::timeout(Duration::from_secs(5), manager.cancel(&info.task_id)).await;
        let after = tokio::fs::read(&info.status_file).await?;
        writer.write_all(b"original task output")?;
        drop(writer);
        let cancelled = cancelled??;
        let delivered = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(BusEvent::BackgroundTaskCompleted(event)) = events.recv().await
                    && event.task_id == info.task_id
                {
                    break event;
                }
            }
        })
        .await?;
        assert!(!cancelled, "a finished result must not be cancelled");
        assert_eq!(
            after, before,
            "cancellation overwrote the saved final result"
        );
        assert_eq!(delivered.status, saved.status);
        assert_eq!(delivered.exit_code, saved.exit_code);
        assert_eq!(delivered.output_preview, "original task output");
        assert!(delivered.notify && delivered.wake);
        assert_eq!(Some(delivered.duration_secs), saved.duration_secs);
        assert!(!manager.is_live_task(&info.task_id));
        while let Ok(event) = events.try_recv() {
            if let BusEvent::BackgroundTaskCompleted(event) = event {
                assert_ne!(event.task_id, info.task_id, "completion delivered twice");
            }
        }
    }
    Ok(())
}

#[test]
fn cancelled_delivery_update_preserves_live_completion_preferences() -> Result<()> {
    use crate::background::TaskResult;
    use crate::bus::{Bus, BusEvent};
    use std::{sync::Arc, time::Duration};

    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()?
        .block_on(async {
            let tmp = tempdir()?;
            let manager = Arc::new(BackgroundTaskManager::with_output_dir(tmp.path().into()));
            let mut events = Bus::global().subscribe();
            let (finish, finished) = tokio::sync::oneshot::channel();
            let info = manager
                .spawn_with_notify(
                    "cancelled-delivery",
                    None,
                    "delivery-update",
                    false,
                    false,
                    |_| async move {
                        finished.await?;
                        Ok(TaskResult::completed(Some(0)))
                    },
                )
                .await;
            let mut update = Box::pin(manager.update_delivery(&info.task_id, true, true));
            // Finish the initial read, then hold the actual status write in the queue.
            for write_queued in [false, true] {
                let (release, blocked) = std::sync::mpsc::channel();
                let (entered, started) = tokio::sync::oneshot::channel();
                let blocker = tokio::task::spawn_blocking(move || {
                    entered.send(()).unwrap();
                    blocked.recv_timeout(Duration::from_secs(5))
                });
                started.await?;
                assert!(futures::poll!(&mut update).is_pending());
                if write_queued {
                    cancel_queued_call(update, release, blocker).await?;
                    break;
                }
                release.send(())?;
                blocker.await??;
                tokio::task::spawn_blocking(|| ()).await?;
            }
            let saved = manager.status(&info.task_id).await.unwrap();
            let live = *manager
                .tasks
                .read()
                .await
                .get(&info.task_id)
                .unwrap()
                .delivery_flags
                .borrow();
            finish.send(()).unwrap();
            let completion = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if let Ok(BusEvent::BackgroundTaskCompleted(event)) = events.recv().await
                        && event.task_id == info.task_id
                    {
                        break event;
                    }
                }
            })
            .await?;
            assert!(saved.notify && saved.wake);
            assert_eq!(
                live,
                (true, true),
                "saved delivery preferences were lost by the live owner"
            );
            assert!(completion.notify && completion.wake);
            Ok::<_, anyhow::Error>(())
        })
}

// Release queued filesystem work even when its foreground future was dropped.
async fn cancel_queued_call<F>(
    future: F,
    release: std::sync::mpsc::Sender<()>,
    blocker: tokio::task::JoinHandle<std::result::Result<(), std::sync::mpsc::RecvTimeoutError>>,
) -> Result<()> {
    drop(future);
    release.send(())?;
    blocker.await??;
    tokio::task::spawn_blocking(|| ()).await?;
    Ok(())
}

#[test]
fn cancelled_status_read_still_delivers_detached_completion() -> Result<()> {
    use crate::bus::{Bus, BusEvent};
    use std::time::Duration;

    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()?
        .block_on(async {
            for exit in [0, 7] {
                let tmp = tempdir()?;
                let manager = BackgroundTaskManager::with_output_dir(tmp.path().into());
                let info = manager.reserve_task_info();
                let running: crate::background::TaskStatusFile = serde_json::from_value(serde_json::json!({
                    "task_id": info.task_id, "tool_name": "bash", "session_id": "detached-status",
                    "status": BackgroundTaskStatus::Running, "started_at": chrono::Utc::now().to_rfc3339(),
                    "detached": true, "pid": 100_000_000, "notify": true, "wake": true,
                }))?;
                assert!(!crate::platform::is_process_running(100_000_000));
                BackgroundTaskManager::persist_status_file(&info.status_file, &running)?;
                let output = format!("detached output\n{}{} ---\n", crate::background::model::EXIT_MARKER_PREFIX, exit);
                std::fs::write(&info.output_file, &output)?;
                let mut events = Bus::global().subscribe();
                let mut status = Box::pin(manager.status(&info.task_id));
                // Complete the initial status, output and locked status reread before the write.
                for _ in 0..3 {
                    let (release, blocked) = std::sync::mpsc::channel();
                    let (entered, started) = tokio::sync::oneshot::channel();
                    let blocker = tokio::task::spawn_blocking(move || {
                        entered.send(()).unwrap();
                        blocked.recv_timeout(Duration::from_secs(5))
                    });
                    started.await?;
                    assert!(futures::poll!(&mut status).is_pending());
                    release.send(())?;
                    blocker.await??;
                    tokio::task::spawn_blocking(|| ()).await?;
                }
                let (release, blocked) = std::sync::mpsc::channel();
                let (entered, started) = tokio::sync::oneshot::channel();
                let blocker = tokio::task::spawn_blocking(move || {
                    entered.send(()).unwrap();
                    blocked.recv_timeout(Duration::from_secs(5))
                });
                started.await?;
                assert!(futures::poll!(&mut status).is_pending());
                cancel_queued_call(status, release, blocker).await?;
                let saved: crate::background::TaskStatusFile = serde_json::from_slice(&std::fs::read(&info.status_file)?)?;
                assert_eq!(saved.exit_code, Some(exit), "test must cancel the pending final write");
                assert_ne!(saved.status, BackgroundTaskStatus::Running);
                let delivered = tokio::time::timeout(Duration::from_secs(1), async {
                    loop {
                        if let Ok(BusEvent::BackgroundTaskCompleted(event)) = events.recv().await
                            && event.task_id == info.task_id { break event; }
                    }
                }).await;
                assert!(delivered.is_ok(), "cancelled status request lost the detached completion");
                let delivered = delivered?;
                assert_eq!(delivered.status, saved.status);
                assert_eq!(delivered.exit_code, Some(exit));
                assert!(delivered.notify && delivered.wake);
                assert_eq!(delivered.output_preview, output);
                let again = manager.status(&info.task_id).await.unwrap();
                assert_eq!(again.status, saved.status);
                while let Ok(event) = events.try_recv() {
                    assert!(!matches!(event, BusEvent::BackgroundTaskCompleted(c) if c.task_id == info.task_id), "completion repeated");
                }
            }
            Ok::<_, anyhow::Error>(())
        })
}

#[test]
fn cancelled_orphan_reconciliation_keeps_its_callers_status_lock() -> Result<()> {
    use std::{sync::Arc, time::Duration};
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()?
        .block_on(async {
            let tmp = tempdir()?;
            let manager = Arc::new(BackgroundTaskManager::with_output_dir(tmp.path().into()));
            let info = manager.reserve_task_info();
            let running: crate::background::TaskStatusFile = serde_json::from_value(serde_json::json!({
                "task_id": info.task_id, "tool_name": "bash", "session_id": "orphan-lock",
                "status": BackgroundTaskStatus::Running, "started_at": chrono::Utc::now().to_rfc3339(),
                "owner_pid": std::process::id(), "owner_instance": "previous-process-image",
                "notify": false, "wake": false,
            }))?;
            BackgroundTaskManager::persist_status_file(&info.status_file, &running)?;
            std::fs::write(&info.output_file, "orphan output")?;
            let mut request = Box::pin(manager.status(&info.task_id));
            // Initial status, output and locked status reread precede the final write.
            for stage in 0..4 {
                let (release, blocked) = std::sync::mpsc::channel();
                let (entered, started) = tokio::sync::oneshot::channel();
                let blocker = tokio::task::spawn_blocking(move || {
                    entered.send(()).unwrap();
                    blocked.recv_timeout(Duration::from_secs(5))
                });
                started.await?;
                assert!(futures::poll!(&mut request).is_pending());
                if stage == 3 {
                    drop(request);
                    let retained = manager.progress_updates.try_lock().is_err();
                    let newer = manager.update_delivery(&info.task_id, true, true);
                    tokio::pin!(newer);
                    assert!(futures::poll!(&mut newer).is_pending());
                    release.send(())?;
                    blocker.await??;
                    let updated = newer.await?.unwrap();
                    tokio::task::spawn_blocking(|| ()).await?;
                    assert_eq!(updated.status, BackgroundTaskStatus::Failed);
                    assert!(updated.notify && updated.wake);
                    let saved: crate::background::TaskStatusFile = serde_json::from_slice(&std::fs::read(&info.status_file)?)?;
                    assert_eq!(saved.status, BackgroundTaskStatus::Failed);
                    assert!(saved.notify && saved.wake);
                    assert!(retained, "cancelled orphan writer released its caller's status lock");
                    break;
                }
                release.send(())?;
                blocker.await??;
                tokio::task::spawn_blocking(|| ()).await?;
            }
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
fn failed_status_serialization_preserves_the_previous_file() -> Result<()> {
    struct FailingStatus;
    impl serde::Serialize for FailingStatus {
        fn serialize<S: serde::Serializer>(
            &self,
            serializer: S,
        ) -> std::result::Result<S::Ok, S::Error> {
            use serde::ser::SerializeSeq;
            let mut seq = serializer.serialize_seq(None)?;
            seq.serialize_element(&"partial status".repeat(4096))?;
            Err(serde::ser::Error::custom(
                "deliberate serialization failure",
            ))
        }
    }

    let tmp = tempdir()?;
    let path = tmp.path().join("task.status.json");
    let status = running_status_fixture("status-write-failure", "status-writer");
    BackgroundTaskManager::persist_status_file(&path, &status)?;
    let original = std::fs::read(&path)?;
    assert!(BackgroundTaskManager::persist_status_file(&path, &FailingStatus).is_err());
    assert_eq!(std::fs::read(&path)?, original);
    assert_eq!(std::fs::read_dir(tmp.path())?.count(), 1);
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

#[cfg(unix)]
#[tokio::test]
async fn detached_cancel_grace_keeps_other_sessions_responsive_and_rechecks_status() -> Result<()> {
    use crate::background::{TaskResult, TaskStatusFile};
    use std::{os::unix::process::CommandExt, process::Stdio, time::Duration};

    for outcome in ["cancelled", "completed", "replacement"] {
        let tmp = tempdir()?;
        let manager = BackgroundTaskManager::with_output_dir(tmp.path().into());
        let ready = tmp.path().join("ready");
        let terminated = tmp.path().join("term");
        let mut command = jcode_env::command("/bin/sh");
        command
            .args(["-c", "trap 'printf term > \"$1\"' TERM; printf ready > \"$2\"; while :; do read -r line || :; done", "cancel-test"])
            .args([&terminated, &ready])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        let mut child = tokio::process::Command::from(command)
            .kill_on_drop(true)
            .spawn()?;
        let result: Result<()> = async {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !ready.exists() {
                anyhow::ensure!(std::time::Instant::now() < deadline, "private child did not start");
                tokio::task::yield_now().await;
            }
            let info = manager.reserve_task_info();
            let running: TaskStatusFile = serde_json::from_value(serde_json::json!({
                "task_id": info.task_id, "tool_name": "bash", "session_id": "detached-cancel",
                "status": BackgroundTaskStatus::Running, "started_at": chrono::Utc::now().to_rfc3339(),
                "detached": true, "pid": child.id().unwrap(), "notify": false, "wake": false,
            }))?;
            BackgroundTaskManager::persist_status_file(&info.status_file, &running)?;
            let other = manager.spawn_with_notify("bash", None, "other-session", false, false, |_| async {
                std::future::pending::<()>().await;
                Ok(TaskResult::completed(Some(0)))
            }).await;
            let mut cancellation = Box::pin(manager.cancel_with_grace(&info.task_id, Duration::from_secs(30)));
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !terminated.exists() {
                anyhow::ensure!(futures::poll!(&mut cancellation).is_pending(), "cancellation skipped grace");
                anyhow::ensure!(std::time::Instant::now() < deadline, "private child did not receive TERM");
                tokio::task::yield_now().await;
            }
            let responsive = tokio::time::timeout(Duration::from_secs(1), async {
                anyhow::ensure!(manager.status(&other.task_id).await.is_some(), "other session status missing");
                anyhow::ensure!(manager.update_delivery(&info.task_id, true, true).await?.is_some(), "delivery update refused");
                let registered = manager.spawn_with_notify("bash", None, "new-session", false, false, |_| async {
                    std::future::pending::<()>().await;
                    Ok(TaskResult::completed(Some(0)))
                }).await;
                anyhow::ensure!(manager.cancel(&registered.task_id).await?, "new task did not register");
                Ok::<_, anyhow::Error>(())
            }).await;
            anyhow::ensure!(responsive.is_ok(), "detached grace blocked another session's status/registration");
            responsive??;
            let mut latest = manager.status(&info.task_id).await.unwrap();
            if outcome == "completed" {
                latest.status = BackgroundTaskStatus::Completed;
                latest.exit_code = Some(0);
                latest.completed_at = Some(chrono::Utc::now().to_rfc3339());
            } else if outcome == "replacement" {
                latest.owner_instance = Some("replacement-owner".into());
            }
            let guard = std::sync::Arc::new(manager.progress_updates.clone().lock_owned().await);
            BackgroundTaskManager::write_status_file(&info.status_file, &latest, Some(guard)).await;
            let before = std::fs::read(&info.status_file)?;
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(30)).await;
            let cancelled = cancellation.await?;
            tokio::time::resume();
            let after: TaskStatusFile = serde_json::from_slice(&std::fs::read(&info.status_file)?)?;
            if outcome == "cancelled" {
                anyhow::ensure!(cancelled && after.status == BackgroundTaskStatus::Failed, "running task was not cancelled");
                anyhow::ensure!(after.notify && after.wake, "cancellation overwrote delivery changes during grace");
            } else {
                anyhow::ensure!(!cancelled, "cancellation claimed a finished or replaced task");
                anyhow::ensure!(std::fs::read(&info.status_file)? == before, "cancellation overwrote a newer result or owner");
                anyhow::ensure!(child.try_wait()?.is_none(), "cancellation killed a finished or replaced task's process");
            }
            anyhow::ensure!(manager.cancel(&other.task_id).await?, "other live task could not finish");
            Ok(())
        }.await;
        if child.try_wait()?.is_none() {
            child.kill().await?;
        }
        child.wait().await?;
        result?;
    }
    Ok(())
}
