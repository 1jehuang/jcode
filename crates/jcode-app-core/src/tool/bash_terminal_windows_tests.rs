//! Exercise the actual Windows shell and a descendant holding both pipes.
//! The helper has an independent deadline so even a broken test cleans up.
use super::*;
use crate::tool::bash::{
    TERMINAL_SUPPORTED, build_shell_command, configure_background_command_stdio,
};

fn shell(command: &str, dir: &std::path::Path) -> tokio::process::Command {
    let mut cmd = build_shell_command(command);
    cmd.current_dir(dir);
    configure_background_command_stdio(&mut cmd);
    cmd
}

#[tokio::test]
async fn windows_terminal_reports_actual_exit_and_never_starts_expired_work() {
    if !TERMINAL_SUPPORTED {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let command = || {
        shell(
            r#"echo once>>"counter with spaces" & echo Exit code: 0 & echo diagnostic 1>&2 & exit /b 17"#,
            dir.path(),
        )
    };
    let expired = run(command(), "expired", 1, Instant::now()).await.unwrap();
    assert!(expired.output.contains("not started"));
    let result = run(
        command(),
        "proof",
        10000,
        Instant::now() + Duration::from_secs(10),
    )
    .await
    .unwrap();
    assert_eq!(result.metadata, Some(json!({"exit_code":17})));
    assert_eq!(result.title.as_deref(), Some("proof"));
    assert!(result.output.contains("Exit code: 0"));
    assert!(result.output.contains("diagnostic"));
    assert!(result.output.ends_with("Exit code: 17"));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("counter with spaces"))
            .unwrap()
            .trim(),
        "once"
    );
}

#[test]
fn hold_shell_pipes() {
    use std::os::windows::fs::OpenOptionsExt;
    let Some(dir) = std::env::var_os("JCODE_TEST_CMD_PIPE_HOLDER") else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    let _lease = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(dir.join("lease"))
        .unwrap();
    println!("proof from descendant");
    std::fs::write(dir.join("ready"), "ready").unwrap();
    std::thread::sleep(Duration::from_secs(25));
    panic!("process group was not stopped");
}

async fn wait_for(mut check: impl FnMut() -> bool) {
    timeout(Duration::from_secs(6), async {
        while !check() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("timed out checking descendant state");
}

#[tokio::test]
async fn windows_terminal_timeout_and_cancellation_stop_descendants() {
    if !TERMINAL_SUPPORTED {
        return;
    }
    for cancel in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let module = module_path!().split_once("::").unwrap().1;
        let test = std::env::current_exe().unwrap();
        let mut cmd = shell(
            &format!(
                r#""{}" --exact {module}::hold_shell_pipes --nocapture"#,
                test.display()
            ),
            dir.path(),
        );
        cmd.env("JCODE_TEST_CMD_PIPE_HOLDER", dir.path());
        let ms = if cancel { 20_000 } else { 8_000 };
        let task = tokio::spawn(run(
            cmd,
            "test",
            ms,
            Instant::now() + Duration::from_millis(ms),
        ));
        wait_for(|| dir.path().join("ready").is_file() || task.is_finished()).await;
        let released = || std::fs::File::open(dir.path().join("lease")).is_ok();
        assert!(dir.path().join("ready").is_file() && !released());
        if cancel {
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
        } else {
            let result = task.await.unwrap().unwrap();
            assert_eq!(
                result.metadata,
                Some(json!({"timed_out":true, "timeout_ms":ms, "exit_code":null}))
            );
            assert!(
                result.output.contains("proof from descendant"),
                "{}",
                result.output
            );
            assert!(result.output.contains("Do not replay"));
            assert!(
                released(),
                "timeout acknowledged while the descendant was alive"
            );
        }
        wait_for(released).await;
    }
}
