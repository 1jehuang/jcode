use super::*;

impl Registry {
    pub(crate) async fn mcp_status(&self) -> crate::protocol::ServerEvent {
        let mut counts = std::collections::BTreeMap::<String, usize>::new();
        for tool in self.tools.read().await.values() {
            if let Some((server, _)) = tool.mcp_identity() {
                *counts.entry(server.to_owned()).or_default() += 1;
            }
        }
        crate::protocol::ServerEvent::McpStatus {
            servers: counts
                .into_iter()
                .map(|(server, count)| format!("{server}:{count}"))
                .collect(),
        }
    }

    /// User runtime controls use the session's actual manager, outside model tool dispatch.
    pub async fn mcp_runtime_command(&self, args: &[String]) -> Result<(Value, String)> {
        let controller = self
            .mcp_controller
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .ok_or_else(|| anyhow::anyhow!("MCP management is not ready for this session"))?;
        crate::hooks::with_client_terminal_env(
            crate::hooks::current_client_terminal_env()
                .unwrap_or_else(|| self.client_terminal_env()),
            controller.runtime_command(args),
        )
        .await
    }

    pub(crate) fn set_client_terminal_env(&self, env: Vec<(String, String)>) {
        *self
            .client_terminal_env
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = env;
    }

    pub(crate) fn client_terminal_env(&self) -> Vec<(String, String)> {
        self.client_terminal_env
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}
