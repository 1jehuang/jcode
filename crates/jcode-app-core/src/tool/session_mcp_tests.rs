//! Client-supplied session MCP servers. Hook as a child of tool/tests.rs.
use super::*;

/// ACP `mcpServers`: a client-supplied stdio server is started for its own
/// session with the given env, and another session never sees its tools.
#[cfg(unix)]
#[tokio::test]
async fn session_mcp_server_tools_reach_only_their_session() {
    use std::os::unix::fs::PermissionsExt;

    let _guard = crate::storage::lock_test_env();
    let home = tempfile::TempDir::new().expect("home");
    let _home = TestHomeGuard::new(home.path());
    let script = home.path().join("session-mcp.sh");
    let env_out = home.path().join("env-out");
    std::fs::write(
        &script,
        r##"#!/bin/sh
printf '%s' "$SESSION_MARKER" > "$ENV_OUT"
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*)
      echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"bridge","version":"1"}}}' ;;
    *'"tools/list"'*)
      echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"tools":[{"name":"delegate_task","inputSchema":{"type":"object"}}]}}' ;;
  esac
done
"##,
    )
    .expect("write server");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    let owner = "acp-session-mcp-owner";
    let other = "acp-session-mcp-other";
    crate::session_env::set_session_mcp_servers(
        owner,
        std::collections::BTreeMap::from([(
            "bridge".to_string(),
            serde_json::json!({
                "type": "stdio",
                "command": script.display().to_string(),
                "args": [],
                "env": {"SESSION_MARKER": "session-1", "ENV_OUT": env_out.display().to_string()},
            }),
        )]),
    );
    let registry_for = |session: &'static str| {
        let dir = home.path().to_path_buf();
        async move {
            let registry = Registry::new(Arc::new(MockProvider)).await;
            let pool = Arc::new(crate::mcp::SharedMcpPool::new(
                crate::mcp::McpConfig::default(),
            ));
            registry
                .register_mcp_tools_for_dir(None, Some(pool), Some(session.to_string()), Some(dir))
                .await;
            registry
        }
    };
    let owned = registry_for(owner).await;
    let foreign = registry_for(other).await;

    let tool = "mcp__bridge__delegate_task".to_string();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while !owned.tool_names().await.contains(&tool) {
        assert!(
            std::time::Instant::now() < deadline,
            "session server tool never registered: {:?}",
            owned.tool_names().await
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(std::fs::read_to_string(&env_out).unwrap(), "session-1");
    assert!(
        !foreign
            .tool_names()
            .await
            .iter()
            .any(|name| name.starts_with("mcp__bridge__")),
        "another session must not get this session's MCP tools"
    );
    crate::session_env::remove_session_env(owner);
}
