//! Purpose: Verify credential isolation at the actual MCP child launch boundary.
//! Invariants: Ambient sentinel credentials are restored and configured credentials remain explicit.
//! Outbound module/file tree:
//! crates/jcode-base/src/mcp/process_isolation_tests.rs
//! ├── crates/jcode-base/src/env.rs
//! ├── crates/jcode-base/src/mcp/client.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── external: std [test]
//! └── external: tokio [test]
use super::*;

struct Restore(Vec<(&'static str, Option<std::ffi::OsString>)>);
impl Drop for Restore {
    fn drop(&mut self) {
        for (key, value) in self.0.drain(..) {
            match value {
                Some(value) => crate::env::set_var(key, value),
                None => crate::env::remove_var(key),
            }
        }
    }
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn actual_stdio_spawn_filters_sentinel_and_preserves_runtime_defaults() {
    let _lock = crate::storage::lock_test_env();
    let keys = [
        "JCODE_TEST_SENTINEL_API_KEY",
        "JCODE_TEST_SENTINEL_TOKEN",
        "GOOGLE_APPLICATION_CREDENTIALS",
    ];
    let _restore = Restore(
        keys.iter()
            .map(|key| (*key, std::env::var_os(key)))
            .collect(),
    );
    for key in keys {
        crate::env::set_var(key, "ambient-must-not-leak");
    }
    let mut config = super::tests::fake_server_config();
    // Resolve a bare executable through the preserved PATH. HOME is needed by
    // package launchers and server runtimes, and must survive the filtering.
    config.command = "sh".into();
    config.args[1] = config.args[1].replace("\"$PWD\"", "\"${JCODE_TEST_SENTINEL_API_KEY-unset}|${JCODE_TEST_SENTINEL_TOKEN-unset}|${GOOGLE_APPLICATION_CREDENTIALS-unset}|${PATH:+path}|${HOME:+home}\"");
    let mut client = McpClient::connect("env-sentinel".into(), &config)
        .await
        .unwrap();
    let expected_home = if std::env::var_os("HOME").is_some() {
        "home"
    } else {
        ""
    };
    assert_eq!(
        client.server_info().unwrap().name,
        format!("unset|unset|unset|path|{expected_home}")
    );
    client.shutdown().await;
    config.env.insert(
        "JCODE_TEST_SENTINEL_API_KEY".into(),
        "configured-only".into(),
    );
    let mut client = McpClient::connect("explicit-env".into(), &config)
        .await
        .unwrap();
    assert_eq!(
        client.server_info().unwrap().name,
        format!("configured-only|unset|unset|path|{expected_home}")
    );
    client.shutdown().await;
}
