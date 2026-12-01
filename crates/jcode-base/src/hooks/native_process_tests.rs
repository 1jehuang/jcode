//! Purpose: Verify native gate timeout covers blocked stdin.
//! Invariants: Timeout config environment is restored under the shared test lock.
//! Outbound module/file tree:
//! crates/jcode-base/src/hooks/native_process_tests.rs
//! ├── crates/jcode-base/src/env.rs
//! ├── crates/jcode-base/src/hooks.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── external: std [test]
//! └── external: tokio [test]
use super::*;

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn native_gate_nonreading_stdin_fails_open_within_configured_deadline() {
    let _lock = crate::storage::lock_test_env();
    let key = "JCODE_HOOK_PRE_TOOL_TIMEOUT_MS";
    struct Restore(Option<std::ffi::OsString>);
    impl Drop for Restore {
        fn drop(&mut self) {
            match self.0.take() {
                Some(value) => crate::env::set_var("JCODE_HOOK_PRE_TOOL_TIMEOUT_MS", value),
                None => crate::env::remove_var("JCODE_HOOK_PRE_TOOL_TIMEOUT_MS"),
            }
        }
    }
    let _restore = Restore(std::env::var_os(key));
    crate::env::set_var(key, "100");
    let start = std::time::Instant::now();
    let result = run_pre_tool_command(
        "/bin/sleep 30",
        &HookEvent::new("pre_tool"),
        "bash",
        &"x".repeat(4 * 1024 * 1024),
    )
    .await;
    assert_eq!(result, CommandVerdict::default());
    assert!(start.elapsed() < std::time::Duration::from_secs(2));
}
