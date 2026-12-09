//! Shared runner for synchronous hooks (gates, transformers, feedback).
//!
//! The child runs in its own process group. Stdin is written then closed,
//! stdout and stderr are read by bounded reader tasks, and everything runs
//! under one deadline. When the deadline passes the whole process group is
//! killed, so a grandchild that inherited the output pipes cannot keep a
//! reader blocked past the timeout.

use std::process::{ExitStatus, Stdio};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

/// Bytes kept from stderr. Anything beyond is drained and discarded.
const STDERR_CAPTURE_LIMIT: usize = 1024 * 1024;

/// Bytes kept from stdout. Hooks may return a complete rewritten tool input,
/// which can itself be large, so this is well above the stderr limit. Output
/// beyond it is drained and reported through `RunOutput::stdout_truncated`.
pub(super) const STDOUT_CAPTURE_LIMIT: usize = 16 * 1024 * 1024;

/// What to do with the child's stderr.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StderrMode {
    Capture,
    Discard,
}

/// Completed run of a synchronous hook command.
#[derive(Debug)]
pub(super) struct RunOutput {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    /// True when stdout exceeded [`STDOUT_CAPTURE_LIMIT`] and was cut.
    pub stdout_truncated: bool,
    pub stderr: Vec<u8>,
}

#[derive(Debug)]
pub(super) enum RunError {
    Spawn(std::io::Error),
    Io(std::io::Error),
    Timeout,
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Spawn(error) => write!(f, "failed to start: {error}"),
            Self::Io(error) => write!(f, "failed: {error}"),
            Self::Timeout => write!(f, "timed out"),
        }
    }
}

async fn read_bounded<R: AsyncRead + Unpin>(
    mut reader: R,
    limit: usize,
) -> std::io::Result<(Vec<u8>, bool)> {
    let mut kept = Vec::new();
    let mut truncated = false;
    let mut chunk = [0u8; 8192];
    loop {
        let read = reader.read(&mut chunk).await?;
        if read == 0 {
            return Ok((kept, truncated));
        }
        let room = limit.saturating_sub(kept.len());
        truncated |= read > room;
        kept.extend_from_slice(&chunk[..read.min(room)]);
    }
}

#[cfg(unix)]
fn kill_group(pid: Option<u32>) {
    if let Some(pid) = pid
        && let Err(error) = jcode_sys::kill_group(pid as i32, libc::SIGKILL)
        && error.raw_os_error() != Some(libc::ESRCH)
    {
        crate::logging::warn(&format!("Hook process group cleanup failed: {error}"));
    }
}

#[cfg(not(unix))]
fn kill_group(_pid: Option<u32>) {}

/// Kills the child's process group when dropped, unless disarmed. Dropping the
/// run future (for example when a turn is cancelled) skips the explicit
/// `kill_group` calls, and `kill_on_drop` only reaches the direct child, so
/// without this a shell hook's subprocesses would outlive the cancellation.
struct GroupKillGuard {
    pid: Option<u32>,
    armed: bool,
}

impl GroupKillGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for GroupKillGuard {
    fn drop(&mut self) {
        if self.armed {
            kill_group(self.pid);
        }
    }
}

/// Run `std_cmd` with `stdin` bytes, waiting at most `timeout` for the whole
/// exchange. On timeout the process group is killed.
pub(super) async fn run_command(
    std_cmd: std::process::Command,
    stdin: &[u8],
    timeout: Duration,
    stderr_mode: StderrMode,
) -> Result<RunOutput, RunError> {
    let mut std_cmd = std_cmd;
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        std_cmd.process_group(0);
    }
    let mut cmd = tokio::process::Command::from(std_cmd);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(match stderr_mode {
            StderrMode::Capture => Stdio::piped(),
            StderrMode::Discard => Stdio::null(),
        })
        .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(RunError::Spawn)?;
    let pid = child.id();
    let mut guard = GroupKillGuard { pid, armed: true };

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdin_pipe = child.stdin.take();

    let exchange = async {
        let write_stdin = async {
            if let Some(mut pipe) = stdin_pipe {
                // A hook that exits without reading stdin closes the pipe.
                if let Err(error) = pipe.write_all(stdin).await
                    && error.kind() != std::io::ErrorKind::BrokenPipe
                {
                    crate::logging::debug(&format!("Hook stdin write failed: {error}"));
                }
            }
        };
        let read_stdout = async {
            match stdout_pipe {
                Some(pipe) => read_bounded(pipe, STDOUT_CAPTURE_LIMIT).await,
                None => Ok((Vec::new(), false)),
            }
        };
        let read_stderr = async {
            match stderr_pipe {
                Some(pipe) => read_bounded(pipe, STDERR_CAPTURE_LIMIT).await,
                None => Ok((Vec::new(), false)),
            }
        };
        let (_, stdout, stderr, status) =
            tokio::join!(write_stdin, read_stdout, read_stderr, child.wait());
        let (stdout, stdout_truncated) = stdout?;
        Ok::<_, std::io::Error>(RunOutput {
            status: status?,
            stdout,
            stdout_truncated,
            stderr: stderr?.0,
        })
    };

    match tokio::time::timeout(timeout, exchange).await {
        Ok(Ok(output)) => {
            guard.disarm();
            Ok(output)
        }
        Ok(Err(error)) => Err(RunError::Io(error)),
        Err(_elapsed) => Err(RunError::Timeout),
    }
}

#[cfg(all(test, unix))]
mod cancellation_tests {
    use super::*;

    #[tokio::test]
    async fn cancelling_stdin_delivery_stops_hook_descendants() {
        let temp = tempfile::tempdir().unwrap();
        let pid_file = temp.path().join("child.pid");
        let mut command = jcode_env::command("/bin/sh");
        command
            .args(["-c", "sleep 30 & echo $! > \"$1\"; wait", "cancel-fixture"])
            .arg(&pid_file);
        let task = tokio::spawn(async move {
            run_command(
                command,
                &vec![b'x'; 1024 * 1024],
                Duration::from_secs(10),
                StderrMode::Capture,
            )
            .await
        });
        let pid = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(text) = std::fs::read_to_string(&pid_file)
                    && let Ok(pid) = text.trim().parse::<u32>()
                {
                    break pid;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        let pid = pid.expect("fixture child must start");
        let stopped = tokio::time::timeout(Duration::from_secs(2), async {
            while crate::platform::is_process_running(pid) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .is_ok();
        if !stopped {
            // Clean up this fixture's still-live descendant before reporting the failure.
            if let Err(error) = jcode_sys::kill(pid as i32, libc::SIGKILL) {
                assert_eq!(error.raw_os_error(), Some(libc::ESRCH));
            }
            tokio::time::timeout(Duration::from_secs(2), async {
                while crate::platform::is_process_running(pid) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("fixture descendant cleanup");
        }
        assert!(stopped, "hook descendant survived cancellation");
    }
}
