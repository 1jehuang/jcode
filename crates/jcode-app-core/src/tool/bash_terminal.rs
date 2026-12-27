//! A negotiated reverse-worker RPC owns the shell and its pipes until exit.
//! Never hand a still-running command to the device's background manager.
use super::{MAX_OUTPUT_LEN, ToolOutput, command_receipt, truncate_str};
#[cfg(unix)]
use crate::tool::remote_exec::RequestGroup;
use anyhow::Result;
use serde_json::json;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::time::{Duration, Instant, timeout, timeout_at};

// Don't use lines(): even a single unterminated line can grow without bound.
// Preserve a prefix and one extra byte for truncation, then drain to EOF.
async fn capture(mut pipe: impl AsyncRead + Unpin, prefix: &mut Vec<u8>) -> std::io::Result<()> {
    (&mut pipe)
        .take(MAX_OUTPUT_LEN as u64 + 1)
        .read_to_end(prefix)
        .await?;
    tokio::io::copy(&mut pipe, &mut tokio::io::sink()).await?;
    Ok(())
}

enum End {
    Exit(Option<i32>),
    TimedOut,
    Unknown,
}

#[cfg(unix)]
async fn execute(
    mut command: tokio::process::Command,
    deadline: Instant,
    stdout: &mut Vec<u8>,
    stderr: &mut Vec<u8>,
) -> Result<End> {
    let mut group = RequestGroup(Some(command.spawn()?));
    let end = async {
        let Some(child) = group.0.as_mut() else {
            return End::Unknown;
        };
        let (Some(pid), Some(out), Some(err)) =
            (child.id(), child.stdout.take(), child.stderr.take())
        else {
            return End::Unknown;
        };
        // Drain first. The unreaped group leader pins its PID even if a
        // descendant keeps a pipe open after the shell exits.
        let complete = async {
            tokio::try_join!(capture(out, stdout), capture(err, stderr))?;
            child.wait().await
        };
        tokio::pin!(complete);
        match timeout_at(deadline, &mut complete).await {
            Ok(Ok(status)) => End::Exit(status.code()),
            Ok(Err(_)) => End::Unknown,
            Err(_) => {
                let killed = jcode_sys::kill_group(pid as i32, libc::SIGKILL).is_ok();
                if !killed {
                    // Still target the unreaped shell, but don't infer that
                    // its descendants stopped from the leader's status.
                    if let Err(error) = jcode_sys::kill(pid as i32, libc::SIGKILL)
                        && error.raw_os_error() != Some(libc::ESRCH)
                    {
                        crate::logging::warn("Could not terminate timed-out Bash leader");
                    }
                }
                // Keep the same readers and wait future: a sent signal alone
                // is not proof of termination. Bound settlement independently.
                let stopped = timeout(Duration::from_secs(5), complete).await;
                if killed && matches!(stopped, Ok(Ok(_))) {
                    End::TimedOut
                } else {
                    End::Unknown
                }
            }
        }
    }
    .await;
    drop(group);
    Ok(end)
}

#[cfg(windows)]
async fn execute(
    mut command: tokio::process::Command,
    deadline: Instant,
    stdout: &mut Vec<u8>,
    stderr: &mut Vec<u8>,
) -> Result<End> {
    use jcode_sys::windows_job::CommandJob;
    use tokio::process::{ChildStderr, ChildStdout};
    use tokio::time::sleep;

    // The reverse worker has no stdin protocol. Preserve cmd.exe's raw
    // command line, environment and working directory when converting.
    command.stdin(std::process::Stdio::null());
    let (job, mut child) = CommandJob::spawn(command.into_std())?;
    // Once resumed, any loss of evidence must be unknown, not a preflight
    // error that would let an agent execute the command again.
    let complete = async {
        let (Some(out), Some(err)) = (child.stdout.take(), child.stderr.take()) else {
            return Err(std::io::Error::other("Missing shell output pipes"));
        };
        let out = ChildStdout::from_std(out)?;
        let err = ChildStderr::from_std(err)?;
        tokio::try_join!(capture(out, stdout), capture(err, stderr))?;
        // A command can close both pipes before exiting. Do not block an
        // executor or orphan a blocking waiter when the request is cancelled.
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(status);
            }
            sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::pin!(complete);
    Ok(match timeout_at(deadline, &mut complete).await {
        Ok(Ok(status)) => {
            if job.disarm().is_ok() {
                End::Exit(status.code())
            } else {
                End::Unknown
            }
        }
        Ok(Err(_)) => End::Unknown,
        Err(_) => {
            // A successful termination request or a shell exit alone doesn't
            // prove its descendants stopped. Bound the proof independently.
            let settle = async {
                job.terminate()?;
                complete.await?;
                while !job.is_empty()? {
                    sleep(Duration::from_millis(10)).await;
                }
                std::io::Result::Ok(())
            };
            match timeout(Duration::from_secs(5), settle).await {
                Ok(Ok(())) => End::TimedOut,
                _ => End::Unknown,
            }
        }
    })
}

pub(super) async fn run(
    command: tokio::process::Command,
    title: &str,
    timeout_ms: u64,
    deadline: Instant,
) -> Result<ToolOutput> {
    let title = truncate_str(title, MAX_OUTPUT_LEN);
    if Instant::now() >= deadline {
        return Ok(
            ToolOutput::new("Bash timed out before launch. The command was not started.")
                .with_metadata(
                    json!({"timed_out": true, "timeout_ms": timeout_ms, "exit_code": null}),
                )
                .with_title(title),
        );
    }
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let end = execute(command, deadline, &mut stdout, &mut stderr).await?;
    let mut text = String::from_utf8_lossy(&stdout).into_owned();
    if !text.is_empty() && !stderr.is_empty() {
        text.push('\n');
    }
    text.push_str(&String::from_utf8_lossy(&stderr));
    let (mut notice, metadata) = match end {
        End::Exit(code) => return Ok(command_receipt(text, code).with_title(title)),
        #[cfg(windows)]
        End::TimedOut => (
            format!(
                "Bash timed out after {timeout_ms}ms. Stopped the Windows command and confirmed its job is empty."
            ),
            json!({"timed_out": true, "timeout_ms": timeout_ms, "exit_code": null}),
        ),
        #[cfg(unix)]
        End::TimedOut => (
            format!(
                "Bash timed out after {timeout_ms}ms. Sent SIGKILL to its process group and reaped the shell."
            ),
            json!({"timed_out": true, "timeout_ms": timeout_ms, "exit_code": null}),
        ),
        End::Unknown => (
            "Could not confirm Bash termination or collect its final receipt.".to_owned(),
            json!({"bash_outcome_unknown": true, "exit_code": null}),
        ),
    };
    notice.push_str(" Check for partial effects. Do not replay the command.");
    if !text.is_empty() {
        notice.push_str("\n\nPartial output:\n");
        notice.push_str(truncate_str(&text, MAX_OUTPUT_LEN));
        if text.len() > MAX_OUTPUT_LEN {
            notice.push_str("\n... (output truncated)");
        }
    }
    Ok(ToolOutput::new(notice)
        .with_metadata(metadata)
        .with_title(title))
}

#[cfg(all(test, windows))]
#[path = "bash_terminal_windows_tests.rs"]
mod windows_tests;

#[cfg(test)]
#[tokio::test]
async fn capture_keeps_only_a_bounded_binary_prefix() {
    let mut prefix = Vec::new();
    capture(tokio::io::repeat(0xff).take(2_000_000), &mut prefix)
        .await
        .unwrap();
    assert_eq!(prefix.len(), MAX_OUTPUT_LEN + 1);
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn stopping_only_the_leader_does_not_confirm_the_group_outcome() {
    // Deliberately inherit the test's group: the child is not a group
    // leader, so only the direct fallback signal can succeed.
    let mut cmd = tokio::process::Command::new("sleep");
    cmd.arg("5").kill_on_drop(true);
    super::configure_background_command_stdio(&mut cmd);
    let result = run(
        cmd,
        "test",
        100,
        Instant::now() + Duration::from_millis(100),
    )
    .await
    .unwrap();
    assert_eq!(
        result.metadata.unwrap(),
        json!({"bash_outcome_unknown":true,"exit_code":null})
    );
    assert!(result.output.contains("Do not replay"));
}
