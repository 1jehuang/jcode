use super::*;

#[test]
fn acp_mcp_servers_become_mcp_config_entries() {
    let servers = acp_mcp_servers(&json!({"mcpServers": [
        {
            "name": "bridge",
            "command": "/opt/host app/bridge",
            "args": ["/x/main.js", "mcp-bridge"],
            "env": [
                {"name": "RUN_AS_NODE", "value": "1"},
                {"name": "BRIDGE_AUTHORIZATION", "value": "Bearer secret"},
            ],
        },
        {
            "type": "http",
            "name": "web",
            "url": "https://example.test/mcp",
            "headers": [{"name": "Authorization", "value": "Bearer h"}],
        },
    ]}))
    .unwrap();
    assert_eq!(
        servers["bridge"],
        json!({
            "type": "stdio",
            "command": "/opt/host app/bridge",
            "args": ["/x/main.js", "mcp-bridge"],
            "env": {"RUN_AS_NODE": "1", "BRIDGE_AUTHORIZATION": "Bearer secret"},
        })
    );
    assert_eq!(
        servers["web"],
        json!({"type": "http", "url": "https://example.test/mcp", "headers": {"Authorization": "Bearer h"}})
    );
    assert!(
        acp_mcp_servers(&json!({"mcpServers": []}))
            .unwrap()
            .is_empty()
    );
    assert!(acp_mcp_servers(&json!({})).unwrap().is_empty());
}

#[test]
fn malformed_acp_mcp_servers_are_rejected_with_their_index() {
    for (servers, needle) in [
        (json!({"name": "fs"}), "command"),
        (json!({"command": "x"}), "name"),
        (json!({"name": "fs", "command": "x", "args": [1]}), "args"),
        (
            json!({"name": "fs", "command": "x", "env": [{"name": "A"}]}),
            "env",
        ),
        (
            json!({"type": "sse", "name": "s", "url": "http://x"}),
            "sse",
        ),
        (
            json!({"type": "http", "name": "h", "url": "file:///x"}),
            "url",
        ),
        (json!("fs"), "object"),
    ] {
        let err = acp_mcp_servers(&json!({"mcpServers": [servers]})).unwrap_err();
        assert!(err.starts_with("ACP mcpServers[0]:"), "{err}");
        assert!(err.contains(needle), "{err}");
    }
    let duplicate = json!({"mcpServers": [
        {"name": "a", "command": "x"},
        {"name": "a", "command": "y"},
    ]});
    assert!(
        acp_mcp_servers(&duplicate)
            .unwrap_err()
            .contains("duplicate")
    );
    assert!(acp_mcp_servers(&json!({"mcpServers": {}})).is_err());
}

#[test]
fn initialize_advertises_only_working_mcp_transports() {
    let result = initialize_result(&json!({}), AcpProfile::Standard);
    let mcp = &result["agentCapabilities"]["mcpCapabilities"];
    assert_eq!(mcp["http"], true);
    assert_eq!(mcp["sse"], false);
}
