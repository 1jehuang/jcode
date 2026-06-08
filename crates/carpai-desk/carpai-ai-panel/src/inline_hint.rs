//! 内联补全面板 — Ctrl+K 触发
//!
//! 调用 CarpAI Server 的 AI 补全

use carpai_grpc_client::CarpAiClient;
use tracing::info;

pub struct InlineHint {
    client: CarpAiClient,
}

impl InlineHint {
    pub fn new(server_addr: &str) -> Self {
        Self { client: CarpAiClient::new(server_addr) }
    }

    /// 获取内联补全建议
    pub async fn complete(&self, prefix_code: &str, file: &str) -> anyhow::Result<Vec<String>> {
        let prompt = format!(
            "Complete the following code in file '{}':\n```\n{}\n```\nNext line:",
            file, prefix_code,
        );

        let response = self.client.chat(&prompt, "carpai-pro").await?;

        // 取前 3 行作为补全建议
        let suggestions: Vec<String> = response
            .lines()
            .take(3)
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty() && !l.starts_with("```"))
            .collect();

        info!("InlineHint: {} suggestions for {}", suggestions.len(), file);
        Ok(suggestions)
    }
}
