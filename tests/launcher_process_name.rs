//! Linux releases run `jcode-linux-<arch>.bin` behind a `jcode` launcher
//! script. tmux names windows after `argv[0]`, so that name must not leak.
#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Stdio;

/// The argv other processes see for a running `jcode` started as `argv0`.
fn visible_argv(argv0: &str) -> Vec<String> {
    let home = tempfile::tempdir().unwrap();
    // The hibernation waiter starts no server and exits when stdin closes.
    let mut child = jcode_env::command(env!("CARGO_BIN_EXE_jcode"))
        .arg0(argv0)
        .args(["--resume", "session_fox_123"])
        .env("JCODE_HOME", home.path())
        .env("JCODE_HIBERNATE_WAIT", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut notice = Vec::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_until(b'H', &mut notice)
        .unwrap();
    let cmdline = std::fs::read(format!("/proc/{}/cmdline", child.id())).unwrap();
    drop(child.stdin.take());
    child.wait().unwrap();
    String::from_utf8(cmdline)
        .unwrap()
        .split_terminator('\0')
        .map(str::to_string)
        .collect()
}

#[test]
fn release_payload_is_visible_as_jcode() {
    let argv = visible_argv("/opt/jcode/1.2.3/jcode-linux-x86_64.bin");
    // Still the path of the launcher next to the payload, arguments intact.
    assert_eq!(Path::new(&argv[0]), Path::new("/opt/jcode/1.2.3/jcode"));
    assert!(argv[0].ends_with("/jcode"), "{}", argv[0]);
    assert_eq!(argv[1..], ["--resume", "session_fox_123"]);
}

#[test]
fn other_executable_names_are_left_alone() {
    for argv0 in ["jcode", "/usr/bin/jcode", "/opt/jcode-custom"] {
        assert_eq!(visible_argv(argv0)[0], argv0);
    }
}
