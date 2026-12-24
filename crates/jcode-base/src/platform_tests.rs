use super::*;

#[cfg(target_os = "linux")]
#[test]
fn is_process_running_excludes_unreaped_zombies() {
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    assert!(is_process_running(std::process::id()));
    let mut child = jcode_env::command("sh")
        .args(["-c", "exit 0"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn short-lived child");
    let pid = child.id();
    // Do not call try_wait: that would reap the zombie and miss the regression.
    let deadline = Instant::now() + Duration::from_secs(2);
    while is_process_running(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let reported_running = is_process_running(pid);
    let pid_still_exists = jcode_sys::kill(pid as i32, 0).is_ok();
    let status = child.wait().expect("reap test child");
    assert!(status.success());
    assert!(
        pid_still_exists,
        "the assertion must exercise an unreaped PID"
    );
    assert!(!reported_running, "an exited zombie cannot serve requests");
}

#[test]
fn desired_nofile_soft_limit_only_raises_when_possible() {
    assert_eq!(desired_nofile_soft_limit(1024, 524_288, 8192), Some(8192));
    assert_eq!(desired_nofile_soft_limit(8192, 524_288, 8192), None);
    assert_eq!(desired_nofile_soft_limit(1024, 4096, 8192), Some(4096));
}

#[cfg(unix)]
#[test]
fn spawn_detached_creates_new_session() {
    use tempfile::NamedTempFile;

    let output = NamedTempFile::new().expect("temp file");
    let output_path = output.path().to_string_lossy().to_string();
    let parent_sid = jcode_sys::getsid_self();

    let mut cmd = jcode_env::command("sh");
    cmd.arg("-c")
        .arg("ps -o sid= -p $$ > \"$JCODE_TEST_OUTPUT\"")
        .env("JCODE_TEST_OUTPUT", &output_path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());

    let mut child = super::spawn_detached(&mut cmd).expect("spawn detached child");
    let status = child.wait().expect("wait for child");
    assert!(status.success(), "child should exit successfully");

    let child_sid = std::fs::read_to_string(&output_path)
        .expect("read child sid")
        .trim()
        .parse::<u32>()
        .expect("parse child sid");

    assert_eq!(
        child_sid,
        child.id(),
        "detached child should lead its own session"
    );
    assert_ne!(
        child_sid as i32, parent_sid,
        "detached child should not share parent session"
    );
}

#[cfg(windows)]
#[test]
fn is_process_running_reports_exited_children_as_stopped() {
    use std::process::{Command, Stdio};
    use std::time::Duration;

    let mut cmd = jcode_env::command("cmd.exe");
    cmd.args(["/C", "ping -n 3 127.0.0.1 >NUL"])
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let mut child = cmd.spawn().expect("spawn child");
    let pid = child.id();
    assert!(
        super::is_process_running(pid),
        "child should initially be running"
    );

    let status = child.wait().expect("wait for child");
    assert!(status.success(), "child should exit successfully");
    std::thread::sleep(Duration::from_millis(100));

    assert!(
        !super::is_process_running(pid),
        "exited child should not be reported as running"
    );
}

#[cfg(windows)]
#[test]
fn signal_detached_process_group_terminates_descendant_tree() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let temp = tempfile::tempdir().expect("temp dir");
    let ready_path = temp.path().join("child-ready.txt");
    let survived_path = temp.path().join("child-survived.txt");
    let child_script_path = temp.path().join("child.cmd");
    let parent_script_path = temp.path().join("parent.cmd");
    let child_script = concat!(
        "@echo off\r\n",
        "echo ready>\"%~dp0child-ready.txt\"\r\n",
        "ping -n 6 127.0.0.1 >NUL\r\n",
        "echo survived>\"%~dp0child-survived.txt\"\r\n"
    );
    let parent_script = concat!(
        "@echo off\r\n",
        "start \"\" /B cmd.exe /D /C \"\"%~dp0child.cmd\"\"\r\n",
        "ping -n 30 127.0.0.1 >NUL\r\n"
    );
    std::fs::write(&child_script_path, child_script).expect("write child command script");
    std::fs::write(&parent_script_path, parent_script).expect("write parent command script");
    let mut cmd = jcode_env::command("cmd.exe");
    cmd.args(["/D", "/C"])
        .arg(&parent_script_path)
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let mut parent = super::spawn_detached(&mut cmd).expect("spawn detached process tree");
    let parent_pid = parent.id();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready_path.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(ready_path.exists(), "descendant should report ready");
    assert!(super::is_process_running(parent_pid));

    super::signal_detached_process_group(parent_pid, 0).expect("terminate process tree");
    let deadline = Instant::now() + Duration::from_secs(10);
    while super::is_process_running(parent_pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = parent.wait();

    assert!(!super::is_process_running(parent_pid), "parent should stop");
    std::thread::sleep(Duration::from_secs(6));
    assert!(
        !survived_path.exists(),
        "descendant should not survive termination of the detached process tree"
    );
}

#[cfg(windows)]
#[test]
fn spawn_replacement_process_returns_without_waiting_for_child_exit() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let mut cmd = jcode_env::command("cmd.exe");
    cmd.args(["/C", "ping -n 4 127.0.0.1 >NUL"])
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    let start = Instant::now();
    let mut child = super::spawn_replacement_process(&mut cmd)
        .expect("spawn replacement process should succeed");
    let elapsed = start.elapsed();

    assert!(
        elapsed < Duration::from_secs(1),
        "replacement spawn should not block, took {:?}",
        elapsed
    );
    assert!(
        child.try_wait().expect("poll child status").is_none(),
        "replacement child should still be running immediately after spawn"
    );

    child.kill().ok();
    let _ = child.wait();
}

#[test]
fn replace_process_env_overlay_reaches_child_but_explicit_wins() {
    jcode_env::set_var("JCODE_TEST_OVERLAY_EXEC", "1");
    jcode_env::set_var("JCODE_TEST_OVERLAY_EXPLICIT", "overlay");
    let mut cmd = std::process::Command::new("true");
    cmd.env("JCODE_TEST_OVERLAY_EXPLICIT", "explicit");
    super::apply_env_overlay_preserving_explicit(&mut cmd);
    let envs: std::collections::HashMap<_, _> = cmd
        .get_envs()
        .map(|(k, v)| (k.to_os_string(), v.map(|v| v.to_os_string())))
        .collect();
    assert_eq!(
        envs.get(std::ffi::OsStr::new("JCODE_TEST_OVERLAY_EXEC")),
        Some(&Some("1".into()))
    );
    assert_eq!(
        envs.get(std::ffi::OsStr::new("JCODE_TEST_OVERLAY_EXPLICIT")),
        Some(&Some("explicit".into()))
    );
}

#[cfg(windows)]
const REPLACEMENT_HELPER_ENV: &str = "JCODE_TEST_REPLACEMENT_HELPER";

/// Not a test of its own: the two tests below rerun this binary with the env
/// var set, so the real `replace_process` can end a process that is not the
/// test runner. The replacement writes `marker` after about two seconds.
#[cfg(windows)]
#[test]
fn replacement_helper_process() {
    let Some(mode) = jcode_env::var_os(REPLACEMENT_HELPER_ENV) else {
        return;
    };
    let mut cmd = std::process::Command::new("cmd.exe");
    cmd.args(["/C", "ping -n 3 127.0.0.1 >NUL & echo done>marker & exit 7"]);
    let error = if mode == "daemon" {
        super::replace_daemon_process(&mut cmd)
    } else {
        super::replace_process(&mut cmd)
    };
    panic!("replacement did not start: {error}");
}

#[cfg(windows)]
fn run_replacement_helper(mode: &str, dir: &std::path::Path) -> Option<i32> {
    use std::process::Stdio;

    jcode_env::command(std::env::current_exe().expect("test binary"))
        .args(["replacement_helper_process", "--nocapture"])
        .env(REPLACEMENT_HELPER_ENV, mode)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("run helper")
        .code()
}

/// A shell that launched jcode takes the keyboard back as soon as that process
/// exits, so it has to stay until its replacement is done.
#[cfg(windows)]
#[test]
fn replaced_process_stays_until_its_replacement_exits() {
    let dir = tempfile::tempdir().expect("temp dir");

    let code = run_replacement_helper("client", dir.path());

    assert!(
        dir.path().join("marker").exists(),
        "left before the replacement"
    );
    assert_eq!(code, Some(7), "the replacement's exit code is passed on");
}

/// A daemon hands its listeners to the replacement, so it must not linger.
#[cfg(windows)]
#[test]
fn replaced_daemon_exits_without_waiting() {
    let dir = tempfile::tempdir().expect("temp dir");
    let marker = dir.path().join("marker");

    let code = run_replacement_helper("daemon", dir.path());

    assert!(!marker.exists(), "waited for the replacement");
    assert_eq!(code, Some(0));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !marker.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(marker.exists(), "the replacement keeps running");
}
