//! Narrow authority for host-owned MCP inspection and explicit user management.
//! Inbound: Agent inventory and authenticated `/mcp` control only.
//! Outbound: Registry's MCP adapter, never arbitrary registered tools.
use super::super::*;

pub(crate) enum McpManagementAction {
    Inspect,
    Connect(String),
    Disconnect(String),
}

impl Registry {
    pub(crate) async fn execute_mcp_management(
        &self,
        action: McpManagementAction,
        ctx: ToolContext,
    ) -> Result<ToolOutput> {
        let (action, server) = match action {
            McpManagementAction::Inspect => ("inspect", None),
            McpManagementAction::Connect(server) => ("connect", Some(server)),
            McpManagementAction::Disconnect(server) => ("disconnect", Some(server)),
        };
        let tool = self
            .tools
            .read()
            .await
            .get("mcp")
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("MCP management adapter is unavailable"))?;
        // Acquiring the adapter lock may await a concurrent registration.
        // Recheck after that await immediately before management dispatch.
        anyhow::ensure!(
            super::session_execution_mode(&ctx.session_id).mode
                != super::SessionExecutionMode::Planning
                || action == "inspect",
            "Planning permits management inspection only"
        );
        tool.execute(serde_json::json!({"action":action,"server":server}), ctx)
            .await
    }
}
