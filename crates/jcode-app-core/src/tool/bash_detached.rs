use super::{NON_INTERACTIVE_ENV, tool_scratch_dir};
use std::process::Command as StdCommand;

pub(super) fn build_detached_shell_wrapper(command: &str) -> StdCommand {
    let mut cmd = StdCommand::new("bash");
    cmd.arg("-lc")
        .arg(
            r#"(eval "$JCODE_RELOAD_DETACH_COMMAND"); status=$?; printf '\n--- Command finished with exit code: %s ---\n' "$status"; exit "$status""#,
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
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.spawn()
}
