use super::{NON_INTERACTIVE_ENV, tool_scratch_dir};
use std::process::Command as StdCommand;

pub(super) fn build_detached_shell_wrapper(command: &str) -> StdCommand {
    // Supervise the command's own Bash PID without sourcing BASH_ENV twice.
    let mut cmd = StdCommand::new("sh");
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
    jcode_env::apply(&mut cmd);
    cmd
}

pub(super) fn spawn_detached(command: StdCommand) -> std::io::Result<tokio::process::Child> {
    // Tokio reaps dropped children; the existing guard owns process-group cancellation.
    let mut command = tokio::process::Command::from(command);
    super::configure_non_interactive(&mut command);
    command.spawn()
}
