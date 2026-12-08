use super::BackgroundTaskManager;
use crate::bus::BackgroundTaskStatus;
use anyhow::Result;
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

#[tokio::test]
async fn task_completion_replaces_status_without_mutating_open_reader() -> Result<()> {
    use crate::background::{TaskResult, TaskStatusFile};
    use std::io::Read;

    for adopted in [false, true] {
        let tmp = tempdir()?;
        let manager = BackgroundTaskManager::with_output_dir(tmp.path().to_path_buf());
        let (finish_tx, finish_rx) = tokio::sync::oneshot::channel();
        let info = if adopted {
            let handle = tokio::spawn(async move {
                finish_rx.await?;
                Ok(jcode_tool_types::ToolOutput::new("complete"))
            });
            manager.adopt("bash", "atomic-adopt", handle).await
        } else {
            manager
                .spawn("bash", "atomic-spawn", move |_| async move {
                    finish_rx.await?;
                    Ok(TaskResult::completed(Some(0)))
                })
                .await
        };
        let mut reader = std::fs::File::open(&info.status_file)?;
        finish_tx.send(()).unwrap();
        let finished = manager
            .wait(&info.task_id, std::time::Duration::from_secs(5), false)
            .await
            .expect("registered task status must remain readable");
        assert_eq!(finished.task.status, BackgroundTaskStatus::Completed);
        let mut original = String::new();
        reader.read_to_string(&mut original)?;
        let original: TaskStatusFile = serde_json::from_str(&original)?;
        assert_eq!(
            original.status,
            BackgroundTaskStatus::Running,
            "adopted={adopted}"
        );
        assert_eq!(
            manager.status(&info.task_id).await.unwrap().status,
            BackgroundTaskStatus::Completed
        );
    }
    Ok(())
}
