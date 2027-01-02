#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};

#[test]
fn sandbox_uses_only_its_read_only_cli_and_never_echoes_child_output() {
    let bin = env!("CARGO_BIN_EXE_jcode-serverless-tui");
    let root = std::env::temp_dir().join(format!("sandbox-dashboard-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let alias = root.join("jcode-sandbox-tui");
    symlink(bin, &alias).unwrap();
    // A gateway token read would fail with IsADirectory even in demo mode.
    fs::create_dir_all(root.join(".config/jcode/serverless-admin.env")).unwrap();
    let aws = root.join("aws");
    fs::write(&aws, r#"#!/bin/sh
echo private-diagnostic >&2
echo read >> "$HOME/requests"
case "$*" in
    'ecs list-tasks --desired-status '*' --query taskArns --cluster jcode-execution --region us-east-1 --output json '*) ;;
    *) exit 2 ;;
esac
if test "$DENY" = yes; then echo private-response; exit 1; fi
echo '[]'
"#).unwrap();
    fs::set_permissions(&aws, fs::Permissions::from_mode(0o700)).unwrap();
    let mut cmd = jcode_env::command(&alias);
    cmd.env_clear()
        .env("PATH", &root)
        .env("HOME", &root)
        .arg("--dump");
    let requests = root.join("requests");
    let demo = cmd.arg("--demo").output().unwrap();
    assert!(demo.status.success() && demo.stderr.is_empty());
    assert!(String::from_utf8_lossy(&demo.stdout).contains("WARM"));
    assert!(!requests.exists());

    let mut cmd = jcode_env::command(bin);
    cmd.env_clear()
        .env("PATH", &root)
        .env("HOME", &root)
        .args(["--sandbox", "--dump", "80x20"]);
    let cold = cmd.output().unwrap();
    assert!(cold.status.success() && cold.stderr.is_empty());
    assert!(String::from_utf8_lossy(&cold.stdout).contains("Cold"));
    assert_eq!(fs::read_to_string(&requests).unwrap(), "read\nread\n");
    let denied = cmd.env("DENY", "yes").output().unwrap();
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stdout).contains("Offline"));
    for bytes in [&denied.stdout, &denied.stderr] {
        assert!(!String::from_utf8_lossy(bytes).contains("private-"));
    }
    fs::remove_dir_all(root).unwrap();
}
