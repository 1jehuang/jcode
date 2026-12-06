//! Session-scoped MCP servers passed by ACP clients on `session/new`,
//! `session/load` and `session/resume`. Only stdio entries are supported,
//! matching the `mcpCapabilities` the agent advertises; other transports are
//! rejected rather than silently ignored.

use super::*;

/// Parse the ACP `mcpServers` array into jcode MCP server configs. An empty
/// result means the parameter was absent or empty: no servers to connect.
/// Stdio is the only transport the agent advertises, so anything else is an
/// invalid parameter. The ACP shape carries `env` as a list of `{name, value}`
/// objects, unlike jcode's config file map, so the entries are folded into
/// the map the pool expects.
pub(super) fn stdio_mcp_servers_from_params(
    params: &Value,
) -> std::result::Result<Vec<(String, crate::mcp::McpServerConfig)>, String> {
    let Some(servers) = params.get("mcpServers").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut parsed = Vec::new();
    for server in servers {
        let name = server
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| "MCP server entry missing name".to_string())?;
        let transport = server.get("type").and_then(Value::as_str);
        if transport.is_some_and(|transport| transport != "stdio") {
            return Err(format!(
                "MCP server '{name}': only stdio transport is supported"
            ));
        }
        let command = server
            .get("command")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|command| !command.is_empty())
            .ok_or_else(|| format!("MCP server '{name}' missing command"))?;
        let args = server
            .get("args")
            .and_then(Value::as_array)
            .map(|args| {
                args.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_else(|| Vec::new());
        let mut env = std::collections::HashMap::new();
        for entry in server
            .get("env")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let key = entry.get("name").and_then(Value::as_str);
            let value = entry.get("value").and_then(Value::as_str);
            if let Some((key, value)) = key.zip(value) {
                env.insert(key.to_string(), value.to_string());
            }
        }
        if parsed
            .iter()
            .any(|(existing, _): &(String, _)| existing == name)
        {
            return Err(format!("Duplicate MCP server name: {name}"));
        }
        parsed.push((
            name.to_string(),
            crate::mcp::McpServerConfig {
                command: command.to_string(),
                args,
                env,
                shared: true,
                transport: None,
                url: None,
                headers: Default::default(),
                enabled: None,
                disabled: None,
                timeout_secs: None,
            },
        ));
    }
    Ok(parsed)
}

/// Connect every parsed stdio server in a fresh per-session pool. Connection
/// failures surface as a JSON-RPC server error on the creating request; a
/// server that fails to launch must not take the whole session down, matching
/// how the daemon treats configured MCP servers at startup.
pub(super) async fn connect_session_mcp_servers(
    servers: &[(String, crate::mcp::McpServerConfig)],
) -> Result<crate::mcp::SharedMcpPool, String> {
    let pool = crate::mcp::SharedMcpPool::new(Default::default());
    for (name, config) in servers {
        pool.connect_server(name, config)
            .await
            .map_err(|error| format!("MCP server '{name}' failed to connect: {error:#}"))?;
    }
    Ok(pool)
}
