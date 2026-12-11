use super::BackgroundTaskManager;
use crate::bus::{BackgroundTaskCompleted, Bus, BusEvent};
use anyhow::Result;

impl BackgroundTaskManager {
    pub(super) async fn write_status_file(
        path: &std::path::Path,
        status: &super::TaskStatusFile,
        status_guard: Option<std::sync::Arc<tokio::sync::OwnedMutexGuard<()>>>,
    ) {
        Self::write_status_file_with_completion(path, status, status_guard, None).await;
    }

    pub(super) async fn write_status_file_with_completion(
        path: &std::path::Path,
        status: &super::TaskStatusFile,
        status_guard: Option<std::sync::Arc<tokio::sync::OwnedMutexGuard<()>>>,
        completion: Option<BackgroundTaskCompleted>,
    ) {
        let path = path.to_path_buf();
        let status = status.clone();
        if let Err(error) = tokio::task::spawn_blocking(move || {
            // A cancelled caller must not release serialization before replacement.
            let _status_guard = status_guard;
            if let Err(error) = Self::persist_status_file(&path, &status) {
                crate::logging::warn(&format!(
                    "Cannot persist background task status {}: {error}",
                    path.display()
                ));
            }
            // Commit and notify in one owned job, even if the request is cancelled.
            if let Some(completion) = completion {
                Bus::global().publish(BusEvent::BackgroundTaskCompleted(completion));
            }
        })
        .await
        {
            crate::logging::warn(&format!("Background status writer failed: {error}"));
        }
    }

    pub(super) fn persist_status_file(
        path: &std::path::Path,
        status: &impl serde::Serialize,
    ) -> Result<()> {
        use std::io::Write;

        let parent = path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("Background status path has no parent"))?;
        let mut builder = tempfile::Builder::new();
        builder.prefix(".jcode-status-").suffix(".tmp");
        #[cfg(windows)]
        let mut file = builder.make_in(parent, |path| std::fs::File::create_new(path))?;
        #[cfg(not(windows))]
        let mut file = builder.tempfile_in(parent)?;
        {
            let mut writer = std::io::BufWriter::new(file.as_file_mut());
            serde_json::to_writer_pretty(&mut writer, status)?;
            writer.flush()?;
        }
        // std's Windows rename supports replacing a destination held by readers;
        // tempfile's MoveFileExW-only persist does not. Keep normal file attributes.
        #[cfg(windows)]
        std::fs::rename(file.into_temp_path(), path)?;
        #[cfg(not(windows))]
        file.persist(path)?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "status_writer_tests.rs"]
mod tests;
