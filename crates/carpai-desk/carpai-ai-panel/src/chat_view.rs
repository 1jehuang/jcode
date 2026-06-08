//! AI 对话面板 — Ctrl+J 唤起
//!
//! 对接 carpai-grpc-client，调用 CarpAI Server AgentService.ChatCompletion

use carpai_grpc_client::CarpAiClient;
use tracing::info;

pub struct ChatView {
    client: CarpAiClient,
    session_id: String,
}

impl ChatView {
    pub fn new(server_addr: &str) -> Self {
        Self {
            client: CarpAiClient::new(server_addr),
            session_id: uuid_v7(),
        }
    }

    pub async fn send(&self, prompt: &str, model: &str) -> anyhow::Result<String> {
        info!("ChatView::send model={} len={}", model, prompt.len());
        self.client.chat(prompt, model).await
    }

    pub async fn get_history(&self) -> anyhow::Result<String> {
        self.client.get_messages(&self.session_id).await
    }
}

fn uuid_v7() -> String {
    format!("carpai-desk-{}", std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis())
}
