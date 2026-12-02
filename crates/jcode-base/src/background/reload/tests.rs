// Purpose: Test reload-time background task abort and pending completion handoff.
use super::*;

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
