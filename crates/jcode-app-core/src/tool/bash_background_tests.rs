use super::*;
use crate::background::TaskStatusFile;
use crate::bus::BackgroundTaskStatus;

async fn launch(
    manager: &BackgroundTaskManager,
    command: &str,
    timeout_ms: Option<u64>,
) -> crate::background::BackgroundTaskInfo {
    let command = command.to_string();
    manager
        .spawn_with_handoff(
            "bash",
            Some("handoff test".into()),
            "session-handoff-test",
            false,
            false,
            move |path, offer| async move {
                start(build_shell_command(&command), path, timeout_ms, offer).await
            },
        )
        .await
}

async fn finished(manager: &BackgroundTaskManager, task_id: &str) -> TaskStatusFile {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let status = manager.status(task_id).await.expect("status file");
        if status.status != BackgroundTaskStatus::Running {
            return status;
        }
        assert!(Instant::now() < deadline, "task never finished: {status:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn output_has(manager: &BackgroundTaskManager, task_id: &str, text: &str) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !manager
        .output(task_id)
        .await
        .is_some_and(|output| output.contains(text))
    {
        assert!(Instant::now() < deadline, "no {text:?} in the output");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Everything but the exec itself: a second manager on the same directory
/// stands in for the next process image.
async fn reload(old: &BackgroundTaskManager, dir: &std::path::Path) -> BackgroundTaskManager {
    assert_eq!(old.abort_live_tasks_for_reload().await, 0, "task was lost");
    let new = BackgroundTaskManager::with_output_dir(dir.to_path_buf());
    // Neither a sweep nor another server may claim a task in transit.
    assert_eq!(new.reconcile_orphaned_tasks().await, 0);
    assert_eq!(resume_after_reload(&new).await, 1);
    new
}

#[tokio::test]
async fn running_command_crosses_two_reloads_without_losing_a_byte() {
    let dir = tempfile::tempdir().unwrap();
    let first = BackgroundTaskManager::with_output_dir(dir.path().into());
    // The reload lands in the middle of a line on each stream.
    let go = |n: u8| dir.path().join(format!("go{n}"));
    let command = format!(
        "echo one; printf 'half '; printf 'bad ' >&2; until [ -e '{}' ]; do sleep .02; done; \
         echo line; echo news >&2; until [ -e '{}' ]; do sleep .02; done; echo last; exit 7",
        go(1).display(),
        go(2).display()
    );
    let info = launch(&first, &command, None).await;
    output_has(&first, &info.task_id, "one\n").await;
    let started = first.status(&info.task_id).await.unwrap().started_at;

    let begin = Instant::now();
    let second = reload(&first, dir.path()).await;
    assert!(
        begin.elapsed() < Duration::from_secs(5),
        "a kept command must not use up the reload grace period"
    );
    assert!(second.is_live_task(&info.task_id));
    std::fs::write(go(1), "").unwrap();
    output_has(&second, &info.task_id, "half line\n").await;
    output_has(&second, &info.task_id, "[stderr] bad news\n").await;

    let third = reload(&second, dir.path()).await;
    std::fs::write(go(2), "").unwrap();
    let status = finished(&third, &info.task_id).await;
    assert_eq!(status.status, BackgroundTaskStatus::Failed);
    assert_eq!(status.exit_code, Some(7));
    assert_eq!(status.started_at, started);
    let output = third.output(&info.task_id).await.unwrap();
    for once in ["one", "half line", "bad news", "last", "exit code: 7"] {
        assert_eq!(output.matches(once).count(), 1, "{once}: {output}");
    }
}

#[tokio::test]
async fn command_that_exits_during_the_reload_keeps_its_exit_code_and_output() {
    let dir = tempfile::tempdir().unwrap();
    let old = BackgroundTaskManager::with_output_dir(dir.path().into());
    let info = launch(&old, "echo begin; sleep .4; echo end; exit 3", None).await;
    output_has(&old, &info.task_id, "begin").await;
    assert_eq!(old.abort_live_tasks_for_reload().await, 0);
    tokio::time::sleep(Duration::from_millis(900)).await;

    let new = BackgroundTaskManager::with_output_dir(dir.path().into());
    assert_eq!(resume_after_reload(&new).await, 1);
    let status = finished(&new, &info.task_id).await;
    assert_eq!(status.exit_code, Some(3));
    let output = new.output(&info.task_id).await.unwrap();
    assert!(output.contains("begin\nend\n"), "{output}");
    // The descriptors are named once. A second look must not reuse them.
    assert_eq!(resume_after_reload(&new).await, 0);
}

#[tokio::test]
async fn timeout_and_cancel_still_stop_a_command_after_a_reload() {
    let dir = tempfile::tempdir().unwrap();
    let old = BackgroundTaskManager::with_output_dir(dir.path().into());
    let timed = launch(&old, "echo up; sleep 60", Some(1500)).await;
    output_has(&old, &timed.task_id, "up").await;
    let new = reload(&old, dir.path()).await;
    let status = finished(&new, &timed.task_id).await;
    assert_eq!(status.exit_code, Some(124));
    assert!(status.duration_secs.unwrap() < 20.0);
    assert!(status.error.unwrap().contains("timed out"));

    let info = launch(&new, "echo $$; sleep 60", None).await;
    output_has(&new, &info.task_id, "\n").await;
    let pid: u32 = new
        .output(&info.task_id)
        .await
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let last = reload(&new, dir.path()).await;
    assert!(crate::platform::is_process_running(pid));
    assert!(last.cancel(&info.task_id).await.unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    while crate::platform::is_process_running(pid) {
        assert!(
            Instant::now() < deadline,
            "cancelled command still runs: {:?}",
            std::fs::read_to_string(format!("/proc/{pid}/stat"))
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn completion_before_the_session_returns_is_kept_for_it() {
    let dir = tempfile::tempdir().unwrap();
    let old = BackgroundTaskManager::with_output_dir(dir.path().into());
    let info = launch(&old, "echo up; sleep .3", None).await;
    output_has(&old, &info.task_id, "up").await;
    old.update_delivery(&info.task_id, true, true)
        .await
        .unwrap();
    let mut events = crate::bus::Bus::global().subscribe();
    let new = reload(&old, dir.path()).await;
    let done = loop {
        if let crate::bus::BusEvent::BackgroundTaskCompleted(done) = events.recv().await.unwrap()
            && done.task_id == info.task_id
        {
            break done;
        }
    };
    assert!(done.wake && done.notify, "delivery settings were lost");
    assert!(new.was_resumed(&info.task_id));
    new.keep_completion_for_resume(done).await;
    let kept = new
        .take_reload_pending_completions("session-handoff-test")
        .await;
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].task_id, info.task_id);
}

#[tokio::test]
async fn sessions_that_reconnect_together_each_get_only_their_own_recent_completions() {
    let dir = tempfile::tempdir().unwrap();
    let manager = std::sync::Arc::new(BackgroundTaskManager::with_output_dir(dir.path().into()));
    for n in 0..12 {
        for (kind, age) in [("new", 1), ("old", 48)] {
            let task_id = format!("{kind}{n}");
            let at = (chrono::Utc::now() - chrono::Duration::hours(age)).to_rfc3339();
            let status = json!({
                "task_id": task_id, "tool_name": "bash", "session_id": format!("s{n}"),
                "status": "completed", "exit_code": 0, "error": null, "started_at": at,
                "completed_at": at, "duration_secs": 1.0
            });
            std::fs::write(manager.status_path_for(&task_id), status.to_string()).unwrap();
            manager
                .keep_completion_for_resume(crate::bus::BackgroundTaskCompleted {
                    output_file: manager.output_path_for(&task_id),
                    task_id,
                    tool_name: "bash".into(),
                    display_name: None,
                    session_id: format!("s{n}"),
                    status: BackgroundTaskStatus::Completed,
                    exit_code: Some(0),
                    output_preview: String::new(),
                    duration_secs: 1.0,
                    notify: true,
                    wake: true,
                })
                .await;
        }
    }
    let takes = (0..12).map(|n| {
        let manager = manager.clone();
        tokio::spawn(async move {
            let session = format!("s{n}");
            manager.take_reload_pending_completions(&session).await
        })
    });
    let all = futures::future::join_all(takes);
    let all = tokio::time::timeout(std::time::Duration::from_secs(20), all)
        .await
        .expect("sessions must not block each other");
    for (n, take) in all.into_iter().enumerate() {
        let taken = take.unwrap();
        let ids: Vec<_> = taken.iter().map(|done| done.task_id.clone()).collect();
        assert_eq!(ids, [format!("new{n}")]);
    }
}
