use super::*;
use std::process::Command as StdCommand;

pub(super) fn build_detached_shell_wrapper(command: &str) -> StdCommand {
    // Supervise the command's own Bash PID without sourcing BASH_ENV twice.
    let mut cmd = jcode_env::command("sh");
    cmd.arg("-c")
        .arg(
            r#"bash -lc "$JCODE_RELOAD_DETACH_COMMAND"; status=$?; printf '\n--- Command finished with exit code: %s ---\n' "$status"; exit "$status""#,
        )
        .env("JCODE_RELOAD_DETACH_COMMAND", command)
        .envs(NON_INTERACTIVE_ENV.iter().copied())
        .env_remove("SSH_ASKPASS");
    if let Some(dir) = tool_scratch_dir() {
        cmd.env("TMPDIR", &dir).env("JCODE_SCRATCH_DIR", dir);
    }
    cmd
}

pub(super) fn spawn_detached(command: StdCommand) -> std::io::Result<tokio::process::Child> {
    // Tokio reaps dropped children; the existing guard owns process-group cancellation.
    let mut command = tokio::process::Command::from(command);
    super::configure_non_interactive(&mut command);
    command.spawn()
}

/// Tail a detached background task's output file and translate progress lines
/// into background-manager progress updates.
///
/// Detached commands write directly to their output file, so nothing in-process
/// sees their output as it streams. This follower polls the file while the task
/// is `Running`, parsing complete lines from where it left off. It performs one
/// final drain after the task leaves `Running` and then exits.
#[cfg(unix)]
pub(super) fn spawn_detached_progress_follower(task_id: String, output_file: std::path::PathBuf) {
    tokio::spawn(async move {
        let manager = crate::background::global();
        let mut pos: u64 = 0;
        let mut partial: Vec<u8> = Vec::new();
        loop {
            let running = manager
                .status(&task_id)
                .await
                .map(|status| status.status == crate::bus::BackgroundTaskStatus::Running)
                .unwrap_or(false);

            if let Ok(mut file) = tokio::fs::File::open(&output_file).await {
                use tokio::io::AsyncSeekExt;
                if file.seek(std::io::SeekFrom::Start(pos)).await.is_ok() {
                    let mut chunk = Vec::new();
                    if file.read_to_end(&mut chunk).await.is_ok() && !chunk.is_empty() {
                        pos += chunk.len() as u64;
                        partial.extend_from_slice(&chunk);
                        while let Some(newline) = partial.iter().position(|byte| *byte == b'\n') {
                            let line: Vec<u8> = partial.drain(..=newline).collect();
                            let line = String::from_utf8_lossy(&line);
                            if let Ok(Some(update)) = parse_progress_line(line.trim_end()) {
                                apply_progress_update(&task_id, update).await;
                            }
                        }
                    }
                }
            }

            if !running {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    });
}
