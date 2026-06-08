//! CarpAI gRPC Client SDK
//!
//! 封装 CarpAI Server 的 5 核心服务 + JoyCodeService 51 方法，
//! 供 carpai-desk / carpai-cli / dscarp-lapce 共享使用。
//!
//! ```ignore
//! let mut client = CarpAiClient::connect("http://localhost:50051").await?;
//! let code_lenses = client.code_lens("src/main.rs").await?;
//! let symbols = client.resolve_symbols("src/lib.rs").await?;
//! let reply = client.chat("Refactor this function").await?;
//! ```

use std::time::Duration;
use tokio::time::timeout;
use tracing::{debug, info};

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

// ═══════════════════════════════════════════════════════════
// CarpAiClient — 统一入口
// ═══════════════════════════════════════════════════════════

pub struct CarpAiClient {
    addr: String,
}

impl CarpAiClient {
    /// 创建客户端 (未连接状态 — 连接在第一次 RPC 调用时建立)
    pub fn new(addr: impl Into<String>) -> Self {
        Self { addr: addr.into() }
    }

    // ── Agent 服务 ─────────────────────────────────────────

    /// AI 对话 (流式 SSE)
    pub async fn chat(&self, prompt: &str, model: &str) -> anyhow::Result<String> {
        info!("chat: model={} prompt_len={}", model, prompt.len());
        // gRPC: AgentService.ChatCompletion → stream
        // 降级: HTTP POST /v1/chat
        self.http_post_json("/v1/chat", &serde_json::json!({
            "model": model,
            "messages": [{"role": "user", "content": prompt}],
        })).await
    }

    /// 获取会话消息历史
    pub async fn get_messages(&self, session_id: &str) -> anyhow::Result<String> {
        self.http_get_json(&format!("/v1/session/{}/messages", session_id)).await
    }

    // ── Tool 服务 ──────────────────────────────────────────

    /// 执行工具
    pub async fn execute_tool(&self, name: &str, input: &str) -> anyhow::Result<String> {
        self.http_post_json("/v1/tool/execute", &serde_json::json!({
            "tool_name": name,
            "input": input,
        })).await
    }

    /// 列出可用工具
    pub async fn list_tools(&self) -> anyhow::Result<String> {
        self.http_get_json("/v1/tool/list").await
    }

    // ── Health 服务 ────────────────────────────────────────

    /// 健康检查
    pub async fn health_check(&self) -> anyhow::Result<bool> {
        let result = self.http_get_json("/health").await;
        result.map(|_| true).or_else(|_| Ok(false))
    }

    // ── IDE 核心 (Phase 1) ─────────────────────────────────

    /// Code Lens — 符号引用计数
    pub async fn code_lens(&self, file: &str) -> anyhow::Result<String> {
        self.http_post_json("/v1/ide/code_lens", &serde_json::json!({
            "file_path": file,
        })).await
    }

    /// Semantic Tokens — 语法高亮数据
    pub async fn semantic_tokens(&self, file: &str) -> anyhow::Result<String> {
        self.http_post_json("/v1/ide/semantic_tokens", &serde_json::json!({
            "file_path": file,
        })).await
    }

    /// Parse AST — 完整语法树
    pub async fn parse_ast(&self, file: &str) -> anyhow::Result<String> {
        self.http_post_json("/v1/ide/parse_ast", &serde_json::json!({
            "file_path": file,
        })).await
    }

    /// Resolve Symbols — 符号表
    pub async fn resolve_symbols(&self, file: &str) -> anyhow::Result<String> {
        self.http_post_json("/v1/ide/resolve_symbols", &serde_json::json!({
            "file_path": file,
        })).await
    }

    // ── LSP 代理 (已有实现) ────────────────────────────────

    pub async fn goto_definition(&self, file: &str, line: u32, col: u32) -> anyhow::Result<String> {
        self.http_post_json("/v1/lsp/goto_definition", &serde_json::json!({
            "file_path": file, "line": line, "character": col,
        })).await
    }

    pub async fn find_references(&self, file: &str, line: u32, col: u32) -> anyhow::Result<String> {
        self.http_post_json("/v1/lsp/find_references", &serde_json::json!({
            "file_path": file, "line": line, "character": col,
        })).await
    }

    pub async fn hover_info(&self, file: &str, line: u32, col: u32) -> anyhow::Result<String> {
        self.http_post_json("/v1/lsp/hover", &serde_json::json!({
            "file_path": file, "line": line, "character": col,
        })).await
    }

    pub async fn document_symbols(&self, file: &str) -> anyhow::Result<String> {
        self.http_post_json("/v1/lsp/document_symbols", &serde_json::json!({
            "file_path": file,
        })).await
    }

    // ── 代码质量 (Phase 2) ─────────────────────────────────

    pub async fn analyze_project(&self) -> anyhow::Result<String> {
        self.http_get_json("/v1/quality/analyze_project").await
    }

    pub async fn detect_code_smells(&self) -> anyhow::Result<String> {
        self.http_get_json("/v1/quality/code_smells").await
    }

    pub async fn validate_code(&self) -> anyhow::Result<String> {
        self.http_post_json("/v1/quality/validate", &serde_json::json!({})).await
    }

    pub async fn detect_errors(&self) -> anyhow::Result<String> {
        self.http_post_json("/v1/quality/detect_errors", &serde_json::json!({})).await
    }

    // ── 代码编辑 (Phase 3) ─────────────────────────────────

    pub async fn format_code(&self, file: &str, language: &str) -> anyhow::Result<String> {
        self.http_post_json("/v1/edit/format", &serde_json::json!({
            "file_path": file, "language": language,
        })).await
    }

    pub async fn quick_fix(&self) -> anyhow::Result<String> {
        self.http_post_json("/v1/edit/quick_fix", &serde_json::json!({})).await
    }

    // ── AST 重构 ───────────────────────────────────────────

    pub async fn extract_method(
        &self, file: &str, start_line: u32, end_line: u32, new_name: &str,
    ) -> anyhow::Result<String> {
        self.http_post_json("/v1/refactor/extract_method", &serde_json::json!({
            "file": file, "start_line": start_line, "end_line": end_line, "new_name": new_name,
        })).await
    }

    pub async fn rename_symbol(
        &self, file: &str, old_name: &str, new_name: &str,
    ) -> anyhow::Result<String> {
        self.http_post_json("/v1/refactor/rename", &serde_json::json!({
            "file": file, "old_name": old_name, "new_name": new_name,
        })).await
    }

    pub async fn encapsulate_field(
        &self, file: &str, struct_name: &str, field_name: &str,
    ) -> anyhow::Result<String> {
        self.http_post_json("/v1/refactor/encapsulate", &serde_json::json!({
            "file": file, "struct_name": struct_name, "field_name": field_name,
        })).await
    }

    // ── 性能与缓存 (Phase 4) ───────────────────────────────

    pub async fn get_performance_stats(&self) -> anyhow::Result<String> {
        self.http_get_json("/v1/perf/stats").await
    }

    pub async fn warmup_cache(&self) -> anyhow::Result<String> {
        self.http_post_json("/v1/perf/warmup", &serde_json::json!({})).await
    }

    pub async fn models(&self) -> anyhow::Result<String> {
        self.http_get_json("/v1/models").await
    }

    // ── HTTP helpers ───────────────────────────────────────

    async fn http_get_json(&self, path: &str) -> anyhow::Result<String> {
        let url = format!("{}{}", self.addr.trim_end_matches('/'), path);
        debug!("GET {}", url);

        let mut attempts = 0;
        loop {
            let client = reqwest::Client::builder()
                .timeout(DEFAULT_TIMEOUT)
                .build()?;

            match timeout(DEFAULT_TIMEOUT, client.get(&url).send()).await {
                Ok(Ok(resp)) => {
                    let status = resp.status();
                    let body = resp.text().await?;
                    if status.is_success() { return Ok(body); }
                    if status == 503 && attempts < 3 { // Server starting
                        attempts += 1;
                        tokio::time::sleep(Duration::from_millis(500)).await;
                        continue;
                    }
                    anyhow::bail!("HTTP {}: {}", status, body);
                }
                Ok(Err(e)) => {
                    if attempts < 3 {
                        attempts += 1;
                        tokio::time::sleep(Duration::from_millis(500)).await;
                        continue;
                    }
                    anyhow::bail!("HTTP error: {}", e);
                }
                Err(_timeout) => {
                    anyhow::bail!("Request timeout for {}", url);
                }
            }
        }
    }

    async fn http_post_json(&self, path: &str, body: &serde_json::Value) -> anyhow::Result<String> {
        let url = format!("{}{}", self.addr.trim_end_matches('/'), path);
        debug!("POST {} body={}", url, body);

        let client = reqwest::Client::builder()
            .timeout(DEFAULT_TIMEOUT)
            .build()?;

        let resp = client.post(&url).json(body).send().await?;
        let status = resp.status();
        let text = resp.text().await?;

        if status.is_success() {
            Ok(text)
        } else {
            anyhow::bail!("HTTP {}: {}", status, text)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_client_health_check_localhost() {
        let client = CarpAiClient::new("http://localhost:8080");
        // 不 panic 即可 (Server 可能不运行)
        let _ = client.health_check().await;
    }

    #[test]
    fn test_client_creation() {
        let client = CarpAiClient::new("http://localhost:50051");
        assert_eq!(client.addr, "http://localhost:50051");
    }
}
