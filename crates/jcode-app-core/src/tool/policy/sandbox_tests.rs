//! Purpose: Prove Off leaves the shell unchanged, Required contains bash writes on every spawn path, fails closed before spawning, and refuses uncontained tools.
//! Invariants: Required is triggered by per-session write roots, never by mutating JCODE_SANDBOX; test directories live under /tmp, outside the allowed macOS user temp dir.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/tool/policy/sandbox_tests.rs
//! ├── crates/jcode-app-core/src/tool/bash.rs
//! ├── crates/jcode-app-core/src/tool/mod.rs
//! ├── crates/jcode-app-core/src/tool/policy/roots.rs
//! ├── crates/jcode-app-core/src/tool/policy/sandbox.rs
//! ├── crates/jcode-base/src/background.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── external: serde_json [test]
//! ├── external: std [test]
//! ├── external: tempfile [test]
//! └── external: tokio [test]

// Env lock serializes BashTool runs against HOME/JCODE_HOME swaps in sibling tests.
#![allow(clippy::await_holding_lock)]

use super::*;
use crate::tool::{Registry, Tool, ToolContext, ToolExecutionMode};
use std::fs;

fn tmp() -> tempfile::TempDir {
    tempfile::tempdir_in("/tmp").unwrap()
}

/// A session made Required by holding one write root.
fn required_session(tag: &str, root: &Path) -> String {
    let session = format!("sandbox-test-{tag}-{}", std::process::id());
    let staged = roots::stage_add(&session, root, RootAccess::Write).unwrap();
    roots::commit(staged, roots::roots_revision(&session), false).unwrap();
    assert!(required(&session));
    session
}

fn ctx(session: &str, wd: &Path) -> ToolContext {
    ToolContext {
        session_id: session.into(),
        message_id: "sandbox".into(),
        tool_call_id: format!("sandbox-{session}"),
        working_dir: Some(wd.into()),
        stdin_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: ToolExecutionMode::Direct,
    }
}

async fn bash(input: serde_json::Value, ctx: ToolContext) -> anyhow::Result<ToolOutput> {
    crate::tool::bash::BashTool::new().execute(input, ctx).await
}

#[test]
fn env_value_selects_mode_and_typos_fail_closed() {
    for off in [None, Some(""), Some(" off "), Some("OFF")] {
        assert!(!env_requires(off), "{off:?}");
    }
    for on in [Some("required"), Some("Required"), Some("requird")] {
        assert!(env_requires(on), "{on:?}");
    }
}

#[test]
fn off_builds_plain_bash_and_adds_no_metadata() {
    let cmd = shell_command(None);
    assert_eq!(cmd.get_program(), "bash");
    assert_eq!(cmd.get_args().count(), 0);
    let session = "sandbox-test-off-no-roots";
    assert!(!required(session));
    let plan = prepare(session, None, || panic!("Off never asks for scratch")).unwrap();
    assert!(plan.is_none());
    let output = annotate(ToolOutput::new("x"), None);
    assert!(output.metadata.is_none());
}

#[test]
fn sbpl_escapes_quote_and_backslash() {
    assert_eq!(sbpl_escape(r#"a"b\c"#), r#"a\"b\\c"#);
    let profile = sbpl_profile(&[PathBuf::from(r#"/x/we"ird\dir"#)]);
    assert!(
        profile.contains(r#"(subpath "/x/we\"ird\\dir")"#),
        "{profile}"
    );
    assert!(profile.contains("(deny file-write*)"));
}

#[test]
fn write_tools_must_stay_inside_working_dir_even_without_roots() {
    let (wd, outside) = (tmp(), tmp());
    let session = "sandbox-test-write-no-roots";
    assert!(write_contained(
        session,
        Some(wd.path()),
        &wd.path().join("new/file")
    ));
    assert!(!write_contained(
        session,
        Some(wd.path()),
        &outside.path().join("f")
    ));
    assert!(!write_contained(
        session,
        Some(wd.path()),
        &wd.path().join("../escape")
    ));
    #[cfg(unix)]
    {
        let link = wd.path().join("link");
        std::os::unix::fs::symlink(outside.path(), &link).unwrap();
        assert!(!write_contained(session, Some(wd.path()), &link.join("f")));
    }
}

#[tokio::test]
async fn required_refuses_uncontained_tools_and_writes_outside() {
    let (wd, root, outside) = (tmp(), tmp(), tmp());
    let session = required_session("refuse", root.path());
    let context = ctx(&session, wd.path());
    let registry = Registry::empty();
    for name in [
        "apply_patch",
        "lsp",
        "open",
        "macos_computer_use",
        "browser",
        "mcp",
        "mcp_call",
        "mcp__srv__tool",
        "swarm",
        "codemode",
        "schedule",
        "schedule_ambient",
        "selfdev",
        "desktop_selfdev",
        "debug_socket",
    ] {
        let err = registry
            .admit_session_action(name, &json!({}), &context, false, true)
            .unwrap_err();
        assert!(
            err.to_string().contains("sandbox_required_uncontained"),
            "{name}: {err}"
        );
    }
    let err = registry
        .admit_session_action("sdk_callback", &json!({}), &context, true, true)
        .unwrap_err();
    assert!(err.to_string().contains("sandbox_required_uncontained"));
    for (path, ok) in [
        (wd.path().join("a"), true),
        (root.path().join("b"), true),
        (outside.path().join("c"), false),
    ] {
        let args = json!({"file_path": path, "content": "x"});
        for tool in ["write", "edit"] {
            let admitted = registry
                .admit_session_action(tool, &args, &context, false, true)
                .is_ok();
            assert_eq!(admitted, ok, "{tool} {}", path.display());
        }
    }
    assert!(
        registry
            .admit_session_action("write", &json!({}), &context, false, true)
            .is_err(),
        "a write with no path fails closed"
    );
    assert!(super::super::ensure_provider_execution_supported(&session, true, false).is_err());
    roots::clear_roots(&session);
}

#[tokio::test]
async fn forced_unavailable_spawns_nothing() {
    let _lock = crate::storage::lock_test_env();
    let (wd, root) = (tmp(), tmp());
    let session = required_session("unavailable", root.path());
    let marker = wd.path().join("spawned");
    FORCE_UNAVAILABLE.with(|forced| forced.set(true));
    for background in [false, true] {
        let err = bash(
            json!({"command": format!("touch '{}'", marker.display()), "run_in_background": background}),
            ctx(&session, wd.path()),
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string().contains("sandbox_required_unavailable"),
            "{err}"
        );
    }
    FORCE_UNAVAILABLE.with(|forced| forced.set(false));
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(!marker.exists());
    roots::clear_roots(&session);
}

#[cfg(target_os = "macos")]
fn script(wd: &Path, outside: &Path) -> String {
    format!(
        "echo in > '{in_}'; echo out > '{out}'; bash -c \"echo nested > '{nested}'\"; true",
        in_ = wd.join("inside").display(),
        out = outside.join("outside").display(),
        nested = outside.join("nested").display(),
    )
}

#[cfg(target_os = "macos")]
fn assert_contained(wd: &Path, outside: &Path) {
    assert_eq!(fs::read_to_string(wd.join("inside")).unwrap(), "in\n");
    assert!(!outside.join("outside").exists());
    assert!(!outside.join("nested").exists());
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn required_foreground_contains_writes() {
    let _lock = crate::storage::lock_test_env();
    let (wd, root, outside) = (tmp(), tmp(), tmp());
    let session = required_session("fg", root.path());
    let command = format!(
        "{}; echo r > '{}'",
        script(wd.path(), outside.path()),
        root.path().join("in_root").display()
    );
    let output = bash(json!({"command": command}), ctx(&session, wd.path()))
        .await
        .unwrap();
    assert_contained(wd.path(), outside.path());
    assert!(
        root.path().join("in_root").exists(),
        "write root is writable"
    );
    assert!(
        output.output.contains("Operation not permitted"),
        "{}",
        output.output
    );
    let sandbox = &output.metadata.unwrap()["sandbox"];
    assert_eq!(sandbox["backend"], "macos_sandbox_exec");
    assert_eq!(sandbox["filesystem_write"], "contained");
    assert_eq!(sandbox["filesystem_read"], "not_contained");
    assert_eq!(sandbox["network"], "not_contained");
    roots::clear_roots(&session);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn required_background_contains_writes() {
    let _lock = crate::storage::lock_test_env();
    let (wd, root, outside) = (tmp(), tmp(), tmp());
    let session = required_session("bg", root.path());
    let output = bash(
        json!({"command": script(wd.path(), outside.path()), "run_in_background": true, "notify": false}),
        ctx(&session, wd.path()),
    )
    .await
    .unwrap();
    let metadata = output.metadata.unwrap();
    assert_eq!(metadata["sandbox"]["backend"], "macos_sandbox_exec");
    let task_id = metadata["task_id"].as_str().unwrap();
    for _ in 0..100 {
        let status = crate::background::global().status(task_id).await.unwrap();
        if status.status != crate::bus::BackgroundTaskStatus::Running {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_contained(wd.path(), outside.path());
    roots::clear_roots(&session);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn required_detached_contains_writes() {
    let _lock = crate::storage::lock_test_env();
    let (wd, root, outside) = (tmp(), tmp(), tmp());
    let session = required_session("detached", root.path());
    let mut context = ctx(&session, wd.path());
    // AgentTurn + shutdown signal selects the reload-detachable wrapper.
    context.execution_mode = ToolExecutionMode::AgentTurn;
    context.graceful_shutdown_signal = Some(jcode_agent_runtime::InterruptSignal::new());
    let output = bash(
        json!({"command": script(wd.path(), outside.path())}),
        context,
    )
    .await
    .unwrap();
    assert_contained(wd.path(), outside.path());
    assert!(
        output.output.contains("Operation not permitted"),
        "{}",
        output.output
    );
    assert_eq!(
        output.metadata.unwrap()["sandbox"]["backend"],
        "macos_sandbox_exec"
    );
    roots::clear_roots(&session);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn required_working_dir_with_quote_and_backslash_is_writable() {
    let _lock = crate::storage::lock_test_env();
    let (base, root, outside) = (tmp(), tmp(), tmp());
    let wd = base.path().join(r#"we"ird\dir"#);
    fs::create_dir(&wd).unwrap();
    let session = required_session("escape", root.path());
    bash(
        json!({"command": script(&wd, outside.path())}),
        ctx(&session, &wd),
    )
    .await
    .unwrap();
    assert_contained(&wd, outside.path());
    assert!(!base.path().join("inside").exists());
    roots::clear_roots(&session);
}
