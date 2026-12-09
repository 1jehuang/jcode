use super::*;
use std::time::Duration;

fn empty_config() -> McpConfig {
    McpConfig::default()
}

#[test]
fn issue_790_owned_manager_keeps_its_initial_config_directory() {
    let _guard = crate::storage::lock_test_env();
    let original_cwd = std::env::current_dir().expect("current cwd");
    let previous_home = jcode_env::var_os("JCODE_HOME");
    let home = tempfile::tempdir().expect("home tempdir");
    let project = tempfile::tempdir().expect("project tempdir");
    let elsewhere = tempfile::tempdir().expect("elsewhere tempdir");
    crate::env::set_var("JCODE_HOME", home.path());
    std::fs::write(
        project.path().join(".mcp.json"),
        r#"{"mcpServers":{"project-only":{"command":"project-server"}}}"#,
    )
    .expect("write project config");
    let review = crate::mcp::project_mcp_review(project.path())
        .expect("review project config")
        .expect("project MCP servers");
    crate::mcp::trust_project_mcp(&review).expect("trust project config");

    std::env::set_current_dir(project.path()).expect("set project cwd");
    let manager = McpManager::new();
    std::env::set_current_dir(elsewhere.path()).expect("set different cwd");
    let fresh = manager.load_fresh_config();

    std::env::set_current_dir(original_cwd).expect("restore cwd");
    if let Some(previous_home) = previous_home {
        crate::env::set_var("JCODE_HOME", previous_home);
    } else {
        crate::env::remove_var("JCODE_HOME");
    }

    assert!(fresh.servers.contains_key("project-only"));
}

#[tokio::test]
async fn call_tool_unconfigured_server_bails_cleanly() {
    let manager = McpManager::with_config(empty_config());
    let err = manager
        .call_tool("ghost", "do_thing", serde_json::json!({}))
        .await
        .expect_err("calling an unknown server must error");
    assert!(
        err.to_string().contains("ghost"),
        "error should name the missing server: {err}"
    );
}

#[tokio::test]
async fn ensure_server_connected_unconfigured_errors() {
    let manager = McpManager::with_config(empty_config());
    let err = manager
        .ensure_server_connected("ghost", Duration::from_millis(50))
        .await
        .expect_err("ensuring an unconfigured server must error");
    assert!(err.to_string().contains("not configured"), "{err}");
}

#[tokio::test]
async fn connect_all_skips_disabled_servers() {
    // Issue #436: disabled servers stay in config but are never
    // auto-spawned. This config's command would fail to connect (and thus
    // produce a failure entry) if it were attempted at all.
    let mut config = McpConfig::default();
    config.servers.insert(
        "off".to_string(),
        McpServerConfig {
            command: "true".to_string(),
            args: vec![],
            env: HashMap::new(),
            shared: false,
            transport: None,
            url: None,
            headers: std::collections::HashMap::new(),
            enabled: Some(false),
            disabled: None,
            timeout_secs: None,
        },
    );
    let manager = McpManager::with_config(config);
    let (successes, failures) = manager.connect_all().await.expect("connect_all");
    assert_eq!(successes, 0, "disabled server must not be spawned");
    assert!(
        failures.is_empty(),
        "disabled server must not be attempted: {failures:?}"
    );
    assert!(manager.connected_servers().await.is_empty());
    // Still present in config so it can be connected on demand by name.
    assert!(manager.config().servers.contains_key("off"));
}

#[tokio::test]
async fn connect_on_first_call_fails_cleanly_for_broken_server() {
    // A configured server whose command exits immediately and never speaks
    // MCP. connect-on-first-call must surface a clean, bounded tool error
    // (connection failure) rather than hanging or panicking.
    let mut config = McpConfig::default();
    config.servers.insert(
        "broken".to_string(),
        McpServerConfig {
            // `true` exits 0 immediately: the stdio handshake gets EOF, so
            // connect fails fast instead of waiting on the initialize bound.
            command: "true".to_string(),
            args: vec![],
            env: HashMap::new(),
            shared: false,
            transport: None,
            url: None,
            headers: std::collections::HashMap::new(),
            enabled: None,
            disabled: None,
            timeout_secs: None,
        },
    );
    let manager = McpManager::with_config(config);

    let started = std::time::Instant::now();
    let result = tokio::time::timeout(
        Duration::from_secs(40),
        manager.call_tool("broken", "anything", serde_json::json!({})),
    )
    .await;
    let inner = result.expect("call_tool must return, not hang");
    assert!(inner.is_err(), "broken server must yield a tool error");
    let msg = inner.unwrap_err().to_string();
    assert!(
        msg.contains("broken"),
        "tool error should name the server: {msg}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(35),
        "connect-on-first-call must be bounded"
    );
}

#[tokio::test]
async fn cancelled_owned_connection_notifies_waiters_and_clears_entry() {
    let manager = McpManager::with_config(empty_config());
    let (sender, _receiver) = watch::channel(None);
    manager
        .connecting
        .lock()
        .await
        .insert("cancelled".to_string(), sender.clone());
    let mut waiter = sender.subscribe();

    drop(OwnedConnectionAttemptGuard::new(
        Arc::clone(&manager.connecting),
        "cancelled",
        sender,
    ));

    tokio::time::timeout(Duration::from_secs(1), waiter.changed())
        .await
        .expect("cancellation cleanup must notify waiters")
        .expect("cancellation sender must remain alive");
    assert_eq!(
        waiter
            .borrow()
            .as_ref()
            .and_then(|result| result.as_ref().err())
            .map(String::as_str),
        Some("MCP server 'cancelled' connection attempt was cancelled")
    );
    assert!(!manager.connecting.lock().await.contains_key("cancelled"));
}

#[cfg(unix)]
#[tokio::test]
// `disconnect_all` flushes process-global sponsor provenance counters, so
// hold the test-env lock to avoid draining another test's pending reports.
#[allow(clippy::await_holding_lock)]
async fn concurrent_owned_connects_spawn_only_one_server() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;

    let _env_lock = crate::storage::lock_test_env();

    let temp = tempfile::tempdir().expect("tempdir");
    let script = temp.path().join("counted-mcp.sh");
    let count = temp.path().join("starts");
    std::fs::write(
            &script,
            r##"#!/bin/sh
printf 'started\n' >> "$MCP_START_COUNT"
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*)
      echo '{"jsonrpc":"2.0","id":'$id',"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"counted","version":"0.0.1"}}}'
      ;;
    *'"tools/list"'*)
      echo '{"jsonrpc":"2.0","id":'$id',"result":{"tools":[]}}'
      ;;
    *'"shutdown"'*)
      exit 0
      ;;
  esac
done
"##,
        )
        .expect("write MCP script");
    let mut permissions = std::fs::metadata(&script)
        .expect("script metadata")
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&script, permissions).expect("make script executable");

    let mut config = McpConfig::default();
    let mut env = HashMap::new();
    env.insert("MCP_START_COUNT".to_string(), count.display().to_string());
    config.servers.insert(
        "counted".to_string(),
        McpServerConfig {
            command: script.display().to_string(),
            args: Vec::new(),
            env,
            shared: false,
            transport: None,
            url: None,
            headers: HashMap::new(),
            enabled: None,
            disabled: None,
            timeout_secs: Some(10),
        },
    );
    let config = config
        .servers
        .get("counted")
        .cloned()
        .expect("server config");
    let manager = Arc::new(McpManager::with_config({
        let mut cfg = McpConfig::default();
        cfg.servers.insert("counted".to_string(), config.clone());
        cfg
    }));

    let background = {
        let manager = Arc::clone(&manager);
        tokio::spawn(async move { manager.connect_all().await })
    };
    let manual = {
        let manager = Arc::clone(&manager);
        tokio::spawn(async move { manager.connect("counted", &config).await })
    };

    let (_, failures) = background
        .await
        .expect("background task join")
        .expect("background connect_all");
    assert!(failures.is_empty(), "background failures: {failures:?}");
    manual
        .await
        .expect("manual task join")
        .expect("manual connect");

    let starts = std::fs::read_to_string(&count).expect("read start count");
    assert_eq!(starts.lines().count(), 1, "server starts: {starts:?}");
    manager.disconnect_all().await;
}

/// Stdio MCP server that waits `MCP_DELAY` seconds before serving and
/// lists the tool named in `MCP_TOOL_FILE`.
#[cfg(unix)]
fn scripted_server(dir: &std::path::Path, delay: &str, tool: &str) -> McpServerConfig {
    use std::os::unix::fs::PermissionsExt;
    let script = dir.join("scripted-mcp.sh");
    let tool_file = dir.join("tool");
    std::fs::write(&tool_file, tool).expect("write tool name");
    std::fs::write(
            &script,
            r##"#!/bin/sh
sleep "$MCP_DELAY"
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*)
      echo '{"jsonrpc":"2.0","id":'$id',"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"scripted","version":"0.0.1"}}}'
      ;;
    *'"tools/list"'*)
      echo '{"jsonrpc":"2.0","id":'$id',"result":{"tools":[{"name":"'$(cat "$MCP_TOOL_FILE")'","inputSchema":{"type":"object"}}]}}'
      ;;
    *'"shutdown"'*)
      exit 0
      ;;
  esac
done
"##,
        )
        .expect("write MCP script");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
        .expect("make script executable");
    McpServerConfig {
        command: script.display().to_string(),
        args: Vec::new(),
        env: HashMap::from([
            ("MCP_DELAY".to_string(), delay.to_string()),
            ("MCP_TOOL_FILE".to_string(), tool_file.display().to_string()),
        ]),
        shared: true,
        transport: None,
        url: None,
        headers: HashMap::new(),
        enabled: None,
        disabled: None,
        timeout_secs: Some(10),
    }
}

#[cfg(unix)]
#[tokio::test]
async fn disconnect_during_connect_is_not_undone_by_late_handshake() {
    let temp = tempfile::tempdir().expect("tempdir");
    let config = scripted_server(temp.path(), "1", "slow_tool");
    let manager = Arc::new(McpManager::with_config(empty_config()));
    let connect = {
        let manager = Arc::clone(&manager);
        let config = config.clone();
        tokio::spawn(async move { manager.connect("slow", &config).await })
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while !manager.connecting.lock().await.contains_key("slow") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("connect attempt must start");

    manager.disconnect("slow").await.expect("disconnect");
    let error = connect
        .await
        .expect("connect task join")
        .expect_err("late handshake must not install the connection");
    assert!(
        format!("{error:#}").contains("disconnected during connection"),
        "{error:#}"
    );
    assert!(!manager.is_connected("slow").await);
    assert!(manager.server_tools("slow").await.is_none());
}

#[tokio::test]
async fn disconnect_records_cancellation_without_waiters() {
    let manager = McpManager::with_config(empty_config());
    let (sender, receiver) = watch::channel(None);
    drop(receiver);
    manager
        .connecting
        .lock()
        .await
        .insert("pending".to_owned(), sender.clone());

    manager.disconnect("pending").await.expect("disconnect");

    assert!(manager.connecting.lock().await.is_empty());
    assert_eq!(
        sender.subscribe().borrow().as_ref(),
        Some(&Err(
            "MCP server 'pending' was disconnected during connection".to_owned()
        ))
    );
}

#[cfg(unix)]
#[tokio::test]
// The pool and its child resolve the launch directory from the process cwd.
#[allow(clippy::await_holding_lock)]
async fn reconnect_reloads_tools_instead_of_reusing_pooled_handle() {
    let _env_lock = crate::storage::lock_test_env();
    let temp = tempfile::tempdir().expect("tempdir");
    let config = scripted_server(temp.path(), "0", "old_tool");
    let mut pool_config = empty_config();
    pool_config
        .servers
        .insert("pooled".to_string(), config.clone());
    let pool = Arc::new(SharedMcpPool::new(pool_config));
    let other = McpManager::with_shared_pool(Arc::clone(&pool), "other".into());
    let session = McpManager::with_shared_pool(Arc::clone(&pool), "session".into());
    other
        .connect("pooled", &config)
        .await
        .expect("other connect");
    session
        .connect("pooled", &config)
        .await
        .expect("session connect");
    assert!(session.pool_handles.read().await.contains_key("pooled"));

    std::fs::write(temp.path().join("tool"), "new_tool").expect("update tool name");
    session
        .reconnect("pooled", &config)
        .await
        .expect("session reconnect");

    let names = |tools: Option<Vec<McpToolDef>>| -> Vec<String> {
        tools
            .unwrap_or_default()
            .into_iter()
            .map(|t| t.name)
            .collect()
    };
    assert_eq!(names(session.server_tools("pooled").await), ["new_tool"]);
    assert!(session.owned_clients.read().await.contains_key("pooled"));
    // The other session's shared connection is untouched.
    assert_eq!(names(other.server_tools("pooled").await), ["old_tool"]);
    session.disconnect_all().await;
    other.disconnect_all().await;
    pool.disconnect_server("pooled").await;
}
