//! Purpose: Serialize ACP responses and notifications to one bounded output stream.
//! Invariants: JSON-RPC frames never interleave and nonreading clients cannot hold output forever.
//! Outbound module/file tree:
//! src/cli/acp/output.rs
//! ├── src/cli/acp.rs
//! ├── src/cli/acp/control.rs
//! └── external: tokio [runtime]
//! Inbound consuming file tree:
//! src/cli/acp/output.rs
//! └── src/cli/acp.rs
use super::*;
impl AcpRuntime {
    pub(super) async fn write_config_option_update(&self, session: &DaemonSession) -> Result<()> {
        let options = session_config_options(&*session.ui_state.lock().await);
        self.write_notification("session/update",json!({"sessionId":session.session_id,"update":{"sessionUpdate":"config_option_update","configOptions":options}})).await
    }
    pub(super) async fn write_result(&self, id: Value, result: Value) -> Result<()> {
        self.write_value(json!({"jsonrpc":"2.0","id":id,"result":result}))
            .await
    }
    pub(super) async fn write_error_value(
        &self,
        id: Value,
        code: i64,
        message: String,
    ) -> Result<()> {
        self.write_value(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}))
            .await
    }
    pub(super) async fn write_notification(&self, method: &str, params: Value) -> Result<()> {
        self.write_value(json!({"jsonrpc":"2.0","method":method,"params":params}))
            .await
    }
    pub(super) async fn write_jcode_extension_event(
        &self,
        id: &str,
        event: &ServerEvent,
    ) -> Result<()> {
        self.write_notification(
            "_jcode/server_event",
            json!({"sessionId":id,"event":serde_json::to_value(event).unwrap_or(Value::Null)}),
        )
        .await
    }
    pub(super) async fn write_value(&self, value: Value) -> Result<()> {
        tokio::time::timeout(control::CONTROL_TIMEOUT, async {
            let mut output = self.stdout.lock().await;
            let mut line = serde_json::to_string(&value)?;
            line.push('\n');
            output.write_all(line.as_bytes()).await?;
            output.flush().await?;
            Ok::<(), anyhow::Error>(())
        })
        .await
        .context("ACP output timed out")??;
        Ok(())
    }
}
