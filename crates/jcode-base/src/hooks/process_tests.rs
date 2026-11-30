//! Purpose: Exercise real hook child deadlines, bounded output and group cleanup.
//! Invariants: Fixtures own only temporary child groups and directories.
//! Outbound module/file tree:
//! crates/jcode-base/src/hooks/process_tests.rs
//! ├── crates/jcode-base/src/hooks/process.rs
//! ├── crates/jcode-base/src/platform.rs
//! ├── external: std [test]
//! ├── external: tempfile [test]
//! └── external: tokio [test]
use super::*;

fn shell(script: &str) -> Command {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", script]);
    command
}

async fn stopped(pid: u32) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while crate::platform::is_process_running(pid) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "child {pid} survived cleanup"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn nonreading_stdin_deadline_kills_child_and_descendant() {
    let temp = tempfile::tempdir().unwrap();
    let mut command = shell("echo $$ > parent; sleep 30 & echo $! > descendant; wait");
    command.current_dir(temp.path());
    let start = std::time::Instant::now();
    let error = run(
        command,
        &vec![b'x'; 4 * 1024 * 1024],
        Duration::from_millis(300),
    )
    .await
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(start.elapsed() < Duration::from_secs(2));
    for file in ["parent", "descendant"] {
        stopped(
            std::fs::read_to_string(temp.path().join(file))
                .unwrap()
                .trim()
                .parse()
                .unwrap(),
        )
        .await;
    }
}

#[tokio::test]
async fn drains_before_stdin_and_bounds_both_output_streams() {
    let output = run(
        shell("head -c 2000000 /dev/zero; head -c 2000000 /dev/zero >&2; cat >/dev/null; exit 2"),
        &vec![b'x'; 2 * 1024 * 1024],
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout.len(), OUTPUT_LIMIT);
    assert_eq!(output.stderr.len(), OUTPUT_LIMIT);
}

#[tokio::test]
async fn early_exit_and_full_input_preserve_hook_contract() {
    let output = run(
        shell("printf denied >&2; exit 2"),
        &vec![b'x'; 1024 * 1024],
        Duration::from_secs(2),
    )
    .await
    .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stderr, b"denied");
    let output = run(shell("cat"), b"{\"input\":1}", Duration::from_secs(2))
        .await
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"{\"input\":1}");
}

#[tokio::test]
async fn cancellation_kills_owned_group() {
    let temp = tempfile::tempdir().unwrap();
    let mut command = shell("echo $$ > parent; sleep 30 & echo $! > descendant; wait");
    command.current_dir(temp.path());
    let task =
        tokio::spawn(
            async move { run(command, &vec![0; 1024 * 1024], Duration::from_secs(30)).await },
        );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while !temp.path().join("descendant").exists() {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    task.abort();
    let _ = task.await;
    for file in ["parent", "descendant"] {
        stopped(
            std::fs::read_to_string(temp.path().join(file))
                .unwrap()
                .trim()
                .parse()
                .unwrap(),
        )
        .await;
    }
}
