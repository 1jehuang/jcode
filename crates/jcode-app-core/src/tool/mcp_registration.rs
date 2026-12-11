//! Publish cached tools immediately, then reconcile each live MCP connection.
use super::Registry;
use crate::protocol::ServerEvent;
use tokio::sync::mpsc::UnboundedSender;

pub(super) fn notify_client(tx: &UnboundedSender<ServerEvent>, event: ServerEvent) {
    // Registration belongs to the session, not its current client. If the
    // client disconnects, keep populating the tool registry and schema cache.
    if tx.send(event).is_err() {
        crate::logging::debug("MCP registration observer disconnected");
    }
}

impl Registry {
    /// Register MCP tools (MCP management and server tools)
    /// Connections happen in background to avoid blocking startup.
    /// If `event_tx` is provided, sends an McpStatus event when connections complete.
    /// If `shared_pool` is provided, shared servers reuse processes from the pool.
    pub async fn register_mcp_tools(
        &self,
        event_tx: Option<tokio::sync::mpsc::UnboundedSender<crate::protocol::ServerEvent>>,
        shared_pool: Option<std::sync::Arc<crate::mcp::SharedMcpPool>>,
        session_id: Option<String>,
    ) {
        self.register_mcp_tools_for_dir(event_tx, shared_pool, session_id, None)
            .await
    }
}
