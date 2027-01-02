use super::*;
use std::io::Write;
use std::path::Path;

impl BackgroundTaskManager {
    /// Attach the first detached shell's output while its adopting task is running.
    pub async fn attach_running_output(&self, task_id: &str, source: &Path) -> Result<()> {
        anyhow::ensure!(
            source.parent() == Some(self.output_dir.as_path()),
            "Live output must belong to this background manager"
        );
        let current = self.tasks.read().await.get(task_id).map(|task| {
            (
                Arc::clone(&task.output_sources),
                task.started_at_rfc3339.clone(),
            )
        });
        let Some((output_sources, started)) = current else {
            return Ok(());
        };
        let guard = Arc::new(self.progress_updates.clone().lock_owned().await);
        let source = source.to_path_buf();
        let target = self.output_path_for(task_id);
        let status_path = self.status_path_for(task_id);
        tokio::task::spawn_blocking(move || -> Result<()> {
            // Retain serialization even if the awaiting callback is cancelled.
            let _guard = guard;
            let status: TaskStatusFile = crate::storage::read_json(&status_path)?;
            if status.status != BackgroundTaskStatus::Running || status.started_at != started {
                return Ok(());
            }
            let mut sources = output_sources
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if sources.contains(&source) {
                return Ok(());
            }
            anyhow::ensure!(
                std::fs::symlink_metadata(&source)?.file_type().is_file(),
                "Live output must be a regular file"
            );
            if sources.is_empty() && source != target {
                let file = link_replacement(&source)?;
                persist(file, &target)?;
            }
            sources.push(source);
            Ok(())
        })
        .await?
    }

    pub(super) async fn write_output_file(
        path: &Path,
        output: Arc<String>,
        guard: Arc<tokio::sync::OwnedMutexGuard<()>>,
    ) {
        let path = path.to_path_buf();
        if let Err(error) = tokio::task::spawn_blocking(move || {
            let _guard = guard;
            let result = (|| -> Result<()> {
                let parent = path
                    .parent()
                    .ok_or_else(|| anyhow::anyhow!("Output path has no parent"))?;
                let prefix = format!(".jcode-output-{}-", chrono::Utc::now().timestamp());
                let mut builder = tempfile::Builder::new();
                builder.prefix(&prefix).suffix(".tmp");
                #[cfg(windows)]
                let mut file = builder.make_in(parent, |path| std::fs::File::create_new(path))?;
                #[cfg(not(windows))]
                let mut file = builder.tempfile_in(parent)?;
                file.write_all(output.as_bytes())?;
                persist(file, &path)
            })();
            if let Err(error) = result {
                crate::logging::warn(&format!(
                    "Cannot save adopted task output {}: {error}",
                    path.display()
                ));
            }
        })
        .await
        {
            crate::logging::warn(&format!("Background output writer failed: {error}"));
        }
    }
}

fn link_replacement(source: &Path) -> Result<tempfile::NamedTempFile> {
    anyhow::ensure!(
        std::fs::symlink_metadata(source)?.file_type().is_file(),
        "Live output must be a regular file"
    );
    let input = std::fs::File::open(source)?;
    let parent = source
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Live output path has no parent"))?;
    let prefix = format!(".jcode-output-{}-", chrono::Utc::now().timestamp());
    let mut builder = tempfile::Builder::new();
    Ok(builder
        .prefix(&prefix)
        .suffix(".tmp")
        .make_in(parent, |path| {
            let file = input.try_clone()?;
            std::fs::hard_link(source, path)?;
            Ok(file)
        })?)
}

fn persist(file: tempfile::NamedTempFile, target: &Path) -> Result<()> {
    #[cfg(windows)]
    std::fs::rename(file.into_temp_path(), target)?;
    #[cfg(not(windows))]
    file.persist(target)?;
    Ok(())
}

#[cfg(test)]
#[path = "live_output_tests.rs"]
mod tests;
