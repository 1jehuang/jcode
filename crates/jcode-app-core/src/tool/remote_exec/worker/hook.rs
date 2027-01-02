use super::*;

pub(in crate::tool::remote_exec) async fn execute_worker_hook(
    command: &str,
    stdin_json: &str,
    working_dir: Option<PathBuf>,
    timeout_ms: u64,
) -> RemoteHookOutcome {
    let mut cmd = jcode_env::tokio_command("sh");
    cmd.arg("-c")
        .arg(command)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    if let Some(dir) = working_dir {
        cmd.current_dir(dir);
    }
    #[cfg(unix)]
    cmd.process_group(0);
    let Ok(child) = cmd.spawn() else {
        return RemoteHookOutcome {
            exit_code: -1,
            stdout: String::new(),
            stderr: format!("failed to spawn hook command `{command}`"),
            timed_out: false,
        };
    };
    #[cfg(unix)]
    let mut group = RequestGroup(Some(child));
    #[cfg(not(unix))]
    let mut child = child;
    let timeout =
        std::time::Duration::from_millis(timeout_ms.clamp(100, BACKGROUND_COMMAND_TIMEOUT_MS));
    let complete = async {
        use tokio::io::AsyncReadExt;
        #[cfg(unix)]
        let child = group.0.as_mut().context("hook child unavailable")?;
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut out = child.stdout.take().context("hook stdout unavailable")?;
        let mut err = child.stderr.take().context("hook stderr unavailable")?;
        let stdin = child.stdin.take();
        let input = async move {
            if let Some(mut stdin) = stdin {
                stdin.write_all(stdin_json.as_bytes()).await?;
                stdin.shutdown().await?;
            }
            Ok::<_, std::io::Error>(())
        };
        tokio::try_join!(
            async { input.await.context("failed to write hook input") },
            async {
                out.read_to_end(&mut stdout)
                    .await
                    .context("read hook stdout")
            },
            async {
                err.read_to_end(&mut stderr)
                    .await
                    .context("read hook stderr")
            },
        )?;
        let status = child.wait().await?;
        Ok::<_, anyhow::Error>(RemoteHookOutcome {
            exit_code: status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
            timed_out: false,
        })
    };
    match tokio::time::timeout(timeout, complete).await {
        Ok(Ok(output)) => output,
        Ok(Err(err)) => RemoteHookOutcome {
            exit_code: -1,
            stdout: String::new(),
            stderr: format!("hook execution failed: {err:#}"),
            timed_out: false,
        },
        Err(_) => RemoteHookOutcome {
            exit_code: 124,
            stdout: String::new(),
            stderr: format!("hook timed out after {}ms", timeout.as_millis()),
            timed_out: true,
        },
    }
}
