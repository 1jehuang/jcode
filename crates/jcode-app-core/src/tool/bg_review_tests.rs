use super::*;
use crate::wait_registry;
use chrono::Utc;
use tokio::time::Instant;

#[tokio::test(start_paused = true)]
async fn quiet_wait_returns_to_the_model_then_collects_the_original_result() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let manager = background::BackgroundTaskManager::with_output_dir(dir.path().into());
    let sid = "quiet-wait-review";
    let (finish, done) = tokio::sync::oneshot::channel();
    let task = manager
        .spawn_with_notify("bash", None, sid, false, false, |_| async move {
            done.await?;
            Ok(background::TaskResult::completed(Some(0)))
        })
        .await;
    let wait = |seconds| {
        BgTool::execute_with_manager(
            &manager,
            json!({
                "action":"wait", "task_id":task.task_id, "intent":"wait for build",
                "max_wait_seconds":seconds, "return_on_progress":false,
            }),
            ctx(sid),
        )
    };
    for seconds in [0, 60] {
        let start = Instant::now();
        let result = wait(seconds).await?;
        assert_eq!(start.elapsed().as_secs(), seconds);
        assert_eq!(result.metadata.unwrap()["wait_reason"], "timeout");
        assert!(!result.output.contains("Long wait review"));
    }
    let start = Instant::now();
    let result = wait(3600).await?;
    assert_eq!(start.elapsed().as_secs(), 300);
    let meta = result.metadata.unwrap();
    assert_eq!(meta["wait_reason"], "elapsed_review");
    assert_eq!(meta["timed_out"], false);
    assert_eq!(meta["waited_seconds"], 300);
    assert_eq!(meta["status"], "running");
    assert!(result.output.contains("5m 0s") && result.output.contains("faster approach"));
    assert!(!result.output.contains("stall watchdog") && !result.output.contains("Check again"));
    assert!(wait_registry::current(sid).is_none());
    assert!(manager.is_live_task(&task.task_id));
    finish.send(()).unwrap();
    let result = wait(3600).await?.metadata.unwrap();
    assert_eq!(result["task_id"], task.task_id);
    assert_eq!(result["status"], "completed");
    assert_eq!(result["exit_code"], 0);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn repeated_waits_use_persisted_runtime_and_do_not_spin_at_boundaries() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let manager = background::BackgroundTaskManager::with_output_dir(dir.path().into());
    let sid = "continued-wait-review";
    // Tokio's clock controls the wait. Set the persisted wall-clock timestamp
    // separately, as for a task inherited from a different process.
    for (age, expected) in [
        (290, 10),
        (300, 600),
        (898, 2),
        (900, 600),
        (11_100, 600),
        (-5, 300),
    ] {
        let started = (Utc::now() - chrono::Duration::seconds(age)).to_rfc3339();
        std::fs::write(
            manager.status_path_for("external"),
            serde_json::to_vec(&json!({
                "task_id":"external", "tool_name":"test", "session_id":sid,
                "status":BackgroundTaskStatus::Running, "started_at": started,
            }))?,
        )?;
        let start = Instant::now();
        let result = BgTool::execute_with_manager(
            &manager,
            json!({
                "latest":true, "intent":"Wait for external task", "max_wait_seconds": 3600,
            }),
            ctx(sid),
        )
        .await?;
        assert_eq!(result.metadata.unwrap()["wait_reason"], "elapsed_review");
        assert_eq!(start.elapsed().as_secs(), expected, "age={age}");
    }
    Ok(())
}
