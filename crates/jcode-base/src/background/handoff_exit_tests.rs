use super::*;

#[tokio::test]
async fn adopted_exit_metadata_is_validated_only_for_native_shells() {
    for (tool, value, expected_status, expected_code) in [
        (
            "bash",
            serde_json::json!(7),
            BackgroundTaskStatus::Failed,
            Some(7),
        ),
        (
            "bash",
            serde_json::Value::Null,
            BackgroundTaskStatus::Failed,
            None,
        ),
        (
            "bash",
            serde_json::json!(i64::MAX),
            BackgroundTaskStatus::Failed,
            None,
        ),
        (
            "bash",
            serde_json::json!(0),
            BackgroundTaskStatus::Completed,
            Some(0),
        ),
        (
            "bg",
            serde_json::json!(7),
            BackgroundTaskStatus::Completed,
            Some(0),
        ),
        (
            "communicate",
            serde_json::json!(23),
            BackgroundTaskStatus::Completed,
            Some(0),
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let manager = BackgroundTaskManager::with_output_dir(directory.path().to_owned());
        let handle = tokio::spawn(async move {
            Ok(jcode_tool_types::ToolOutput::new("reported task output")
                .with_metadata(serde_json::json!({"exit_code":value})))
        });
        let task = manager
            .adopt_with_options(tool, None, "exit-status-test", false, false, handle)
            .await;
        let finished = manager
            .wait(&task.task_id, std::time::Duration::from_secs(5), false)
            .await
            .unwrap();
        assert_eq!(finished.task.status, expected_status, "{tool}");
        assert_eq!(finished.task.exit_code, expected_code, "{tool}");
        assert_eq!(
            manager.output(&task.task_id).await.unwrap(),
            "reported task output"
        );
    }
}
