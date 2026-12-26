use super::*;
use tempfile::tempdir;

#[tokio::test]
async fn failed_completion_selects_the_cause_before_clipping_without_changing_the_log() -> Result<()>
{
    use crate::message::{
        format_background_task_notification_markdown, parse_background_task_notification_markdown,
    };
    let tmp = tempdir()?;
    let manager = BackgroundTaskManager::with_output_dir(tmp.path().to_path_buf());
    let mut events = Bus::global().subscribe();
    let output = format!(
        "{}\n[stderr] \x1b[31merror[E0308]\x1b[0m: expected 文件, found string\n{}\nerror: could not compile `demo`\n--- Command finished with exit code: 101 ---",
        "[stderr] Compiling a crate\n".repeat(100),
        "    backtrace\n".repeat(100),
    );
    let log = output.clone();
    let info = manager
        .spawn("bash", "late-diagnostic", |path| async move {
            fs::write(path, log).await?;
            Ok(TaskResult::failed(
                Some(101),
                "Command exited with code 101",
            ))
        })
        .await;
    let event = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(BusEvent::BackgroundTaskCompleted(event)) = events.recv().await
                && event.task_id == info.task_id
            {
                break event;
            }
        }
    })
    .await?;
    assert!(event.output_preview.len() <= 500);
    assert_eq!(
        manager
            .output(&info.task_id)
            .await
            .as_ref()
            .map(|o| o.text.as_str()),
        Some(output.as_str())
    );
    let message = format_background_task_notification_markdown(&event);
    let parsed = parse_background_task_notification_markdown(&message).unwrap();
    assert_eq!(
        parsed.failure_summary.as_deref(),
        Some("[E0308]: expected 文件, found string")
    );
    assert_eq!(parsed.exit_label, "exit 101");

    let mut status = manager.status(&info.task_id).await.unwrap();
    let long_path = format!(
        "{}\ncat: {}file: Permission denied",
        "setup\n".repeat(100),
        "目录/".repeat(100)
    );
    let preview = status.completion_preview(long_path);
    assert!(
        preview.len() <= 500 && preview.ends_with("Permission denied"),
        "{preview}"
    );
    let preview = status.completion_preview(format!(
        "{}\nError: invalid DB_PASSWORD=example-value",
        "noise\n".repeat(100)
    ));
    assert!(preview.contains("[REDACTED_SECRET]") && !preview.contains("example-value"));
    status.error = Some("Could not start the build runner".into());
    assert_eq!(
        status.completion_preview(String::new()),
        "Error: Could not start the build runner"
    );
    status.status = BackgroundTaskStatus::Completed;
    let preview = status.completion_preview(output);
    assert!(preview.starts_with("[stderr] Compiling") && !preview.contains("E0308"));
    assert!(preview.len() <= 500);
    Ok(())
}
