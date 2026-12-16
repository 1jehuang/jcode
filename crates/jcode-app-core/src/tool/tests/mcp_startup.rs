use super::*;
use crate::mcp::{McpConfig, McpSchemaCache, SharedMcpPool};
use crate::protocol::ServerEvent;
use serde_json::json;
use std::path::Path;
use std::time::Duration;

// Count actual process starts rather than relying on connected-server counts.
const SERVER: &str = r#"
echo started >> "$1"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*) result='{"protocolVersion":"2024-11-05","capabilities":{}}' ;;
    *'"tools/list"'*) result='{"tools":[{"name":"echo","inputSchema":{"type":"object"}}]}' ;;
    *'"tools/call"'*) result='{"content":[{"type":"text","text":"called"}]}' ;;
    *'"shutdown"'*) break ;;
    *) continue ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;

async fn register(
    home: &Path,
    config: &McpConfig,
) -> (Registry, Arc<SharedMcpPool>, usize, Vec<String>) {
    let registry = Registry::empty();
    let pool = Arc::new(SharedMcpPool::new(config.clone()));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    registry
        .register_mcp_tools_for_dir(
            Some(tx),
            Some(pool.clone()),
            Some("fixture".into()),
            Some(home.into()),
        )
        .await;
    tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(event) = rx.recv().await {
            if let ServerEvent::McpReady {
                tool_count,
                failed_servers,
                ..
            } = event
            {
                return (registry, pool, tool_count, failed_servers);
            }
        }
        panic!("missing ready notification");
    })
    .await
    .expect("MCP startup timed out")
}

#[tokio::test]
async fn independent_daemons_share_cold_discovery_and_defer_warm_calls() {
    let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let home = sandbox.root();
    let counter = home.join("starts");
    let config: McpConfig = serde_json::from_value(json!({"servers": {
        "local": {"command":"/bin/sh", "args":["-c", SERVER, "fixture", counter]},
        "off": {"command":"/bin/sh", "args":["-c", SERVER, "fixture", counter], "disabled":true}
    }}))
    .unwrap();
    config.save_to_file(&home.join("mcp.json")).unwrap();
    let starts = || std::fs::read_to_string(&counter).unwrap().lines().count();
    let (a, b) = tokio::join!(register(home, &config), register(home, &config));
    assert_eq!(starts(), 1);
    for (registry, pool, count, failed) in [a, b] {
        assert!(failed.is_empty(), "{failed:?}");
        assert_eq!(count, 1);
        assert!(
            registry
                .tool_names()
                .await
                .contains(&"mcp__local__echo".into())
        );
        pool.disconnect_all().await;
    }

    // Advertise a now-obsolete tool alongside echo. First actual use must
    // replace this server's catalog, not keep obsolete entries in search.
    let mut defs = McpSchemaCache::load()
        .tools_for("local", &config.servers["local"])
        .unwrap()
        .to_vec();
    let mut obsolete = defs[0].clone();
    obsolete.name = "removed".into();
    defs.push(obsolete);
    McpSchemaCache::sync_server("local", &config.servers["local"], &defs);
    let (registry, pool, count, failed) = register(home, &config).await;
    assert!(failed.is_empty());
    assert_eq!(count, 2);
    assert!(!pool.has_connections().await);
    let search = || {
        registry.execute(
            "mcp_search",
            json!({"server":"local"}),
            mcp_test_context(home),
        )
    };
    assert!(search().await.unwrap().output.contains("removed"));
    assert_eq!(starts(), 1, "advertising and searching are process-free");
    for _ in 0..2 {
        let result = registry
            .execute("mcp__local__echo", json!({}), mcp_test_context(home))
            .await
            .unwrap();
        assert_eq!(result.output, "called");
    }
    assert_eq!(starts(), 2, "only the first call starts a helper");
    assert!(!search().await.unwrap().output.contains("removed"));
    assert!(
        !registry
            .tool_names()
            .await
            .contains(&"mcp__local__removed".into())
    );
    pool.disconnect_all().await;
}

#[tokio::test]
async fn failed_mcp_discovery_cools_down_across_pools_but_allows_config_changes() {
    let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let home = sandbox.root();
    let counter = home.join("starts");
    let mut config: McpConfig = serde_json::from_value(json!({"servers": {
        "local": {"command":"/bin/sh", "args":["-c", "echo bad >> \"$1\"; exit 1", "fixture", counter]}
    }})).unwrap();
    config.save_to_file(&home.join("mcp.json")).unwrap();
    for _ in 0..2 {
        let (_, _, count, failed) = register(home, &config).await;
        assert_eq!(count, 0);
        assert_eq!(failed, ["local"]);
    }
    assert_eq!(std::fs::read_to_string(&counter).unwrap(), "bad\n");
    config.servers.get_mut("local").unwrap().args[1] = SERVER.to_owned();
    config.save_to_file(&home.join("mcp.json")).unwrap();
    let (_, pool, count, failed) = register(home, &config).await;
    assert!(failed.is_empty());
    assert_eq!(count, 1);
    assert_eq!(std::fs::read_to_string(counter).unwrap(), "bad\nstarted\n");
    pool.disconnect_all().await;
}
