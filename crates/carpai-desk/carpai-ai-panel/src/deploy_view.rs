//! Moso 远程部署面板
//!
//! 通过 CarpAI Server → Moso MCP 查询主机 → 本地 SSH 部署

use carpai_grpc_client::CarpAiClient;
use tracing::info;

pub struct DeployView {
    client: CarpAiClient,
}

impl DeployView {
    pub fn new(server_addr: &str) -> Self {
        Self { client: CarpAiClient::new(server_addr) }
    }

    /// 获取可用部署目标
    pub async fn list_targets(&self) -> anyhow::Result<String> {
        self.client.execute_tool("edgeops_list_hosts", r#"{}"#).await
    }

    /// 部署到指定标签的主机
    pub async fn deploy_to(&self, tag: &str, binary_path: &str) -> anyhow::Result<String> {
        let result = self.client.execute_tool("edgeops_deploy_template", &serde_json::json!({
            "tag": tag,
            "binary": binary_path,
        }).to_string()).await?;

        info!("DeployView: deployed to tag={}", tag);
        Ok(result)
    }
}
