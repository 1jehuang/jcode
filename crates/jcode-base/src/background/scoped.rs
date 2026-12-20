use super::*;

impl BackgroundTaskManager {
    /// Read just the ownership record before any reconciliation, task mutation
    /// or output access. Reject a disagreement with the in-memory owner too.
    pub async fn owned_by(&self, session: &str, id: &str) -> bool {
        if !ownership::valid_id(id) {
            return false;
        }
        let path = self.status_path_for(id);
        if !fs::symlink_metadata(&path).await.is_ok_and(|m| m.is_file()) {
            return false;
        }
        let Some(status) = self.read_status_file(&path).await else {
            return false;
        };
        ownership::matches(session, id, &status.session_id, &status.task_id)
            && self
                .tasks
                .read()
                .await
                .get(id)
                .is_none_or(|live| ownership::matches(session, id, &live.session_id, &live.task_id))
    }

    /// Local dependency callers distinguish foreign from missing records for
    /// user diagnostics. The shared runtime must not disclose this distinction.
    pub async fn dependency_status(&self, session: &str, id: &str) -> Option<TaskStatusFile> {
        if session.contains("::") && !self.owned_by(session, id).await {
            return None;
        }
        self.status(id).await
    }

    /// Hosted discovery must not reconcile other owners' stale tasks as a
    /// side effect of listing this session. Never trust a JSON-supplied path.
    pub async fn list_owned(&self, session: &str) -> Vec<TaskStatusFile> {
        let mut tasks = Vec::new();
        if let Ok(mut entries) = fs::read_dir(&self.output_dir).await {
            while let Ok(Some(entry)) = entries.next_entry().await {
                let name = entry.file_name();
                let Some(id) = name.to_str().and_then(|n| n.strip_suffix(".status.json")) else {
                    continue;
                };
                if self.owned_by(session, id).await
                    && let Some(task) = self.status(id).await
                    && ownership::matches(session, id, &task.session_id, &task.task_id)
                {
                    tasks.push(task);
                }
            }
        }
        tasks.sort_by(|a, b| b.task_id.cmp(&a.task_id));
        tasks
    }

    pub(super) fn new_task_id(session: &str) -> String {
        if session.contains("::") {
            // Do not recycle short local IDs in a shared namespace. Retain the
            // time prefix for the existing latest-task sort order.
            format!(
                "{}{}",
                Self::generate_task_id(),
                uuid::Uuid::new_v4().simple()
            )
        } else {
            Self::generate_task_id()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::{BackgroundTaskProgressKind, BackgroundTaskProgressSource};

    #[tokio::test]
    async fn serverless_wait_ignores_foreign_progress_for_same_id() {
        let root = tempfile::tempdir().unwrap();
        let manager = BackgroundTaskManager::with_output_dir(root.path().into());
        let owner = "owner::shared";
        let info = manager
            .spawn("test", owner, |_| std::future::pending())
            .await;
        let waiter = manager.wait(&info.task_id, Duration::from_secs(5), true);
        tokio::pin!(waiter);
        // First poll subscribes before the initial async status read.
        tokio::select! {
            biased;
            _ = &mut waiter => panic!("wait returned before progress"),
            _ = std::future::ready(()) => {}
        }
        for session in ["foreign::shared", owner] {
            Bus::global().publish(BusEvent::BackgroundTaskProgress(
                BackgroundTaskProgressEvent {
                    task_id: info.task_id.clone(),
                    tool_name: "test".into(),
                    display_name: None,
                    session_id: session.into(),
                    progress: BackgroundTaskProgress {
                        kind: BackgroundTaskProgressKind::Determinate,
                        percent: Some(42.0),
                        message: Some(session.into()),
                        current: None,
                        total: None,
                        unit: None,
                        eta_seconds: None,
                        updated_at: Utc::now().to_rfc3339(),
                        source: BackgroundTaskProgressSource::Reported,
                    },
                },
            ));
        }
        let progress = waiter.await.unwrap().progress_event.unwrap();
        assert_eq!(progress.session_id, owner);
        assert_eq!(progress.progress.message.as_deref(), Some(owner));
        assert!(manager.cancel(&info.task_id).await.unwrap());
    }
}
