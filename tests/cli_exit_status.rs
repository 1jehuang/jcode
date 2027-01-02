//! Process-level regressions for clap's CLI exit status and output streams.
use std::path::Path;
use std::process::{Command, Output};

fn cli_command(root: &Path) -> Command {
    let mut command = jcode_env::command(env!("CARGO_BIN_EXE_jcode"));
    command
        .current_dir(root)
        .env_clear()
        .env("HOME", root)
        .env("JCODE_HOME", root.join("jcode"))
        .env("JCODE_NO_TELEMETRY", "1")
        .env("NO_COLOR", "1");
    command
}

fn invoke(args: &[&str]) -> Output {
    let root = tempfile::tempdir().unwrap();
    let output = cli_command(root.path())
        .args(args)
        .output()
        .expect("run jcode CLI");
    assert!(
        !root.path().join("jcode").exists(),
        "parsing must exit before creating application state"
    );
    output
}

#[test]
fn unknown_subcommand_exits_with_usage_error() {
    let output = invoke(&["definitely-not-a-command"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("unrecognized subcommand 'definitely-not-a-command'"));
    assert!(stderr.contains("Usage:"));
}

#[test]
fn unknown_option_exits_with_usage_error() {
    let output = invoke(&["--definitely-not-an-option"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("unexpected argument '--definitely-not-an-option'"));
    assert!(stderr.contains("Usage:"));
}

#[test]
fn help_exits_successfully_on_stdout() {
    let output = invoke(&["--help"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Usage:"));
    assert!(stdout.contains("Commands:"));
}

#[test]
fn version_exits_successfully_on_stdout() {
    let output = invoke(&["--version"]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert!(
        String::from_utf8(output.stdout)
            .unwrap()
            .starts_with("jcode ")
    );
}

#[test]
fn quiet_update_suppresses_status_but_keeps_errors() {
    for quiet in [false, true] {
        let root = tempfile::tempdir().unwrap();
        // An unsupported URL scheme exercises the failure path without a network request.
        let mut command = cli_command(root.path());
        command.env(
            "JCODE_UPDATE_RELEASE_URL",
            "file:///jcode-test/latest-release",
        );
        if quiet {
            command.arg("--quiet");
        }
        let output = command.args(["update", "--stable"]).output().unwrap();
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("Update check failed"), "{stderr}");
        if quiet {
            assert!(output.stdout.is_empty(), "{:?}", output.stdout);
        } else {
            assert!(
                String::from_utf8_lossy(&output.stdout)
                    .contains("Checking GitHub for latest release")
            );
        }
    }
}
