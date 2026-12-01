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

/// Asks the session's attached client to approve one provider-owned tool call
/// (`tool_call_id`, `tool_name`, `input`). Resolves to whether it was allowed.
pub type ToolApprover = std::sync::Arc<
    dyn Fn(
            String,
            String,
            serde_json::Value,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send>>
        + Send
        + Sync,
>;

/// How a provider that runs its own tools must gate them for this session.
#[derive(Clone, Default)]
pub struct ToolApprovalBinding {
    /// Planning mode: only read-only tools may run.
    pub planning: bool,
    /// Set when the attached client answers approval prompts.
    pub approver: Option<ToolApprover>,
}
