//! Purpose: Dispatch closed host MCP inspect, connect and disconnect actions through the registered MCP adapter.
//! Invariants: Planning permits inspection only and is rechecked after the awaited adapter lock immediately before dispatch.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/tool/policy/management.rs
//! ├── crates/jcode-app-core/src/tool/mod.rs
//! ├── crates/jcode-app-core/src/tool/policy/mod.rs
//! ├── external: anyhow [runtime]
//! └── external: serde_json [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/tool/policy/management.rs
//! ├── crates/jcode-app-core/src/tool/policy/management_tests.rs
//! └── crates/jcode-app-core/src/tool/policy/mod.rs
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
