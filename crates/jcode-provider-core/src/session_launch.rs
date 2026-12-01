//! Session-scoped launch context for providers that start their own tools.

use std::collections::BTreeMap;

/// What a session's client supplied for the processes its tools run in.
/// Both maps may hold credentials, so `Debug` prints no env keys or values.
#[derive(Clone, Default, PartialEq)]
pub struct SessionLaunchContext {
    /// Env overlay for tool subprocesses (`set_session_env`, ACP host env).
    pub env: BTreeMap<String, String>,
    /// Client MCP servers as Claude Code `mcpServers` entries keyed by name.
    pub mcp_servers: BTreeMap<String, serde_json::Value>,
}

impl std::fmt::Debug for SessionLaunchContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionLaunchContext")
            .field("env_vars", &self.env.len())
            .field("mcp_servers", &self.mcp_servers.keys().collect::<Vec<_>>())
            .finish()
    }
}
