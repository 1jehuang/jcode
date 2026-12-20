use super::*;

/// The bug this guards against: a foreground command promoted to background at
/// the timeout showed 0% until it completed, because nothing parsed its output
/// for progress. Both the update emitted *before* promotion and updates
/// emitted *after* promotion must reach the background task's status.
#[tokio::test]
async fn test_timeout_promoted_command_reports_intermediate_progress() {
    let tool = BashTool::new();
    // Emits 10% before the 300ms foreground timeout, then 80% about 2s in.
    let input = json!({
        "command": "echo 'progress 10% done'; sleep 2; echo 'progress 80% done'; sleep 1",
        "timeout": 300,
    });
    let ctx = make_ctx(None);

    let result = tool
        .execute(input, ctx)
        .await
        .expect("timeout should promote to background");
    let metadata = result.metadata.expect("expected background metadata");
    assert_eq!(metadata["timeout_promoted"], true);
    let task_id = metadata["task_id"]
        .as_str()
        .expect("task_id should be present")
        .to_string();

    // The pre-promotion update (10%) must be attached at promotion time, and
    // the post-promotion update (80%) must stream in while still running.
    let mut observed: Vec<f32> = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while std::time::Instant::now() < deadline {
        let status = crate::background::global()
            .status(&task_id)
            .await
            .expect("status should exist");
        if let Some(percent) = status.progress.as_ref().and_then(|p| p.percent)
            && observed.last() != Some(&percent)
        {
            observed.push(percent);
        }
        if observed.contains(&80.0) {
            break;
        }
        if status.status != BackgroundTaskStatus::Running {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    assert!(
        observed.contains(&80.0),
        "promoted task should reach 80% via parsed output, saw {observed:?}"
    );
    assert!(
        observed.contains(&10.0),
        "the pre-promotion 10% update should be flushed at promotion, saw {observed:?}"
    );

    let _ = crate::background::global().cancel(&task_id).await;
}

/// Same guarantee for the reload-persistable (detached) path: the command
/// writes straight to its output file, so a follower must translate progress
/// lines into status updates while the task is still running.
#[tokio::test]
async fn test_detached_promoted_command_reports_intermediate_progress() {
    let tool = BashTool::new();
    let signal = jcode_agent_runtime::InterruptSignal::new();
    let ctx = make_agent_ctx(signal);

    let result = tool
        .execute(
            json!({
                "command": "sleep 0.5; echo 'done 3/10 steps'; sleep 2; echo 'done 8/10 steps'; sleep 1",
                "timeout": 200,
            }),
            ctx,
        )
        .await
        .expect("timeout should promote the detached command to background");
    let metadata = result.metadata.expect("expected background metadata");
    assert_eq!(metadata["timeout_promoted"], true);
    let task_id = metadata["task_id"]
        .as_str()
        .expect("task_id should be present")
        .to_string();

    let mut observed: Vec<f32> = Vec::new();
    let mut saw_intermediate_while_running = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while std::time::Instant::now() < deadline {
        let status = crate::background::global()
            .status(&task_id)
            .await
            .expect("status should exist");
        if let Some(percent) = status.progress.as_ref().and_then(|p| p.percent) {
            if observed.last() != Some(&percent) {
                observed.push(percent);
            }
            if status.status == BackgroundTaskStatus::Running && percent < 100.0 {
                saw_intermediate_while_running = true;
            }
        }
        if observed.contains(&80.0) {
            break;
        }
        if status.status != BackgroundTaskStatus::Running {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    assert!(
        observed.contains(&30.0) && observed.contains(&80.0),
        "detached task should report 30% then 80% from parsed output, saw {observed:?}"
    );
    assert!(
        saw_intermediate_while_running,
        "intermediate progress must be visible while the task is still running"
    );

    let output_file = std::path::PathBuf::from(
        metadata["output_file"]
            .as_str()
            .expect("output_file should be present"),
    );
    let status_file = std::path::PathBuf::from(
        metadata["status_file"]
            .as_str()
            .expect("status_file should be present"),
    );
    let _ = crate::background::global().cancel(&task_id).await;
    let _ = tokio::fs::remove_file(output_file).await;
    let _ = tokio::fs::remove_file(status_file).await;
}

#[cfg(unix)]
#[tokio::test]
async fn cancelling_promoted_bash_stops_the_shell_and_its_child() {
    assert_promoted_group_cancelled("sleep 60 & echo $$ $! > pids; wait").await;
}

#[cfg(unix)]
#[tokio::test]
async fn cancelling_promoted_bash_stops_a_child_holding_the_output_pipes() {
    assert_promoted_group_cancelled("sleep 60 & echo $$ $! > pids").await;
}

#[cfg(unix)]
async fn assert_promoted_group_cancelled(command: &str) {
    let dir = tempfile::tempdir().unwrap();
    let mut ctx = make_ctx(None);
    ctx.working_dir = Some(dir.path().to_owned());
    let result = BashTool::new()
        .execute(json!({"command": command, "timeout": 300}), ctx.clone())
        .await
        .expect("promote bash");
    let metadata = result.metadata.unwrap();
    assert_eq!(metadata["timeout_promoted"], true);

    let (shell, child) = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(line) = tokio::fs::read_to_string(dir.path().join("pids")).await
                && let Some((shell, child)) = line.trim().split_once(' ')
            {
                break (shell.parse::<u32>().unwrap(), child.parse::<u32>().unwrap());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("shell and child started");
    let mut cleanup = ProcessGroupKillGuard::new(Some(shell));
    assert!(crate::platform::is_process_running(child));

    let cancelled = crate::tool::bg::BgTool::new()
        .execute(
            json!({
                "action": "cancel",
                "task_id": metadata["task_id"],
                "intent": "Cancel the promoted test command",
            }),
            ctx,
        )
        .await
        .expect("cancel promoted bash");
    assert_eq!(cancelled.metadata.unwrap()["cancelled"], true);
    tokio::time::timeout(Duration::from_secs(10), async {
        while crate::platform::is_process_running(shell)
            || crate::platform::is_process_running(child)
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("bg cancel should stop the entire promoted process group");
    cleanup.disarm();
}

#[cfg(unix)]
#[tokio::test]
async fn normal_bash_exit_leaves_redirected_background_work_running() {
    let dir = tempfile::tempdir().unwrap();
    let mut ctx = make_ctx(None);
    ctx.working_dir = Some(dir.path().to_owned());
    let result = BashTool::new()
        .execute(
            json!({
                "command": "(for i in {1..100}; do if [ -f resume ]; then touch finished; exit; fi; sleep 0.1; done) >/dev/null 2>&1 &",
            }),
            ctx,
        )
        .await
        .expect("shell should exit normally");
    assert!(result.metadata.is_none());
    tokio::fs::write(dir.path().join("resume"), b"")
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !dir.path().join("finished").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("normal exit should leave the redirected job alone");
}
