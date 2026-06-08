//! CarpAI 深度集成 — 编辑器 ↔ CarpAI Server gRPC 桥接
//!
//! 将 carpai-ui 已有的 AI 引擎 (ai.rs 中的 AiHub) 连接到
//! CarpAI Server 的 JoyCodeService 51 方法，替代直接的 DeepSeek 调用。
//!
//! 集成点:
//!   1. Chat → CarpAiClient.chat()           (Ctrl+J 面板)
//!   2. Inline Complete → CarpAiClient.chat() (Ctrl+K 内联)
//!   3. Refactor → CarpAiClient.extract/rename/encapsulate()
//!   4. Debug → CarpAiClient.detect_errors() + quick_fix()
//!   5. Perf → CarpAiClient.get_performance_stats() (状态栏)
//!   6. Deploy → CarpAiClient.execute_tool("edgeops_*") (部署面板)

use carpai_grpc_client::CarpAiClient;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{info, warn};

/// CarpAI 后端连接 — 全局单例
static CARPAI_CLIENT: std::sync::OnceLock<Arc<RwLock<CarpAiBridge>>> = std::sync::OnceLock::new();

pub struct CarpAiBridge {
    client: CarpAiClient,
    connected: bool,
    server_addr: String,
    last_health_check: std::time::Instant,
}

impl CarpAiBridge {
    pub fn connect(addr: &str) -> Arc<RwLock<Self>> {
        CARPAI_CLIENT.get_or_init(|| {
            let bridge = Self {
                client: CarpAiClient::new(addr),
                connected: false,
                server_addr: addr.to_string(),
                last_health_check: std::time::Instant::now(),
            };
            info!("CarpAiBridge: connecting to {}", addr);
            Arc::new(RwLock::new(bridge))
        }).clone()
    }

    pub fn get() -> Option<Arc<RwLock<Self>>> {
        CARPAI_CLIENT.get().cloned()
    }

    /// 健康检查 + 自动重连
    pub async fn ensure_connected(&mut self) -> bool {
        if self.connected && self.last_health_check.elapsed().as_secs() < 10 {
            return true;
        }
        match self.client.health_check().await {
            Ok(true) => {
                self.connected = true;
                self.last_health_check = std::time::Instant::now();
                true
            }
            _ => {
                self.connected = false;
                warn!("CarpAI Server unreachable at {}", self.server_addr);
                false
            }
        }
    }

    // ── Chat API ──────────────────────────────────────────

    pub async fn chat(&self, prompt: &str, model: &str) -> anyhow::Result<String> {
        self.client.chat(prompt, model).await
    }

    // ── IDE API ───────────────────────────────────────────

    pub async fn code_lens(&self, file: &str) -> anyhow::Result<String> {
        self.client.code_lens(file).await
    }

    pub async fn semantic_tokens(&self, file: &str) -> anyhow::Result<String> {
        self.client.semantic_tokens(file).await
    }

    pub async fn parse_ast(&self, file: &str) -> anyhow::Result<String> {
        self.client.parse_ast(file).await
    }

    pub async fn resolve_symbols(&self, file: &str) -> anyhow::Result<String> {
        self.client.resolve_symbols(file).await
    }

    // ── LSP API ───────────────────────────────────────────

    pub async fn goto_definition(&self, file: &str, line: u32, col: u32) -> anyhow::Result<String> {
        self.client.goto_definition(file, line, col).await
    }

    pub async fn find_references(&self, file: &str, line: u32, col: u32) -> anyhow::Result<String> {
        self.client.find_references(file, line, col).await
    }

    // ── Refactor API ──────────────────────────────────────

    pub async fn extract_method(&self, file: &str, s: u32, e: u32, name: &str) -> anyhow::Result<String> {
        self.client.extract_method(file, s, e, name).await
    }

    pub async fn rename_symbol(&self, file: &str, old: &str, new: &str) -> anyhow::Result<String> {
        self.client.rename_symbol(file, old, new).await
    }

    pub async fn encapsulate_field(&self, file: &str, struct_: &str, field: &str) -> anyhow::Result<String> {
        self.client.encapsulate_field(file, struct_, field).await
    }

    // ── Quality API ───────────────────────────────────────

    pub async fn detect_errors(&self) -> anyhow::Result<String> {
        self.client.detect_errors().await
    }

    pub async fn analyze_project(&self) -> anyhow::Result<String> {
        self.client.analyze_project().await
    }

    pub async fn detect_code_smells(&self) -> anyhow::Result<String> {
        self.client.detect_code_smells().await
    }

    pub async fn format_code(&self, file: &str, lang: &str) -> anyhow::Result<String> {
        self.client.format_code(file, lang).await
    }

    pub async fn quick_fix(&self) -> anyhow::Result<String> {
        self.client.quick_fix().await
    }

    // ── Perf API ──────────────────────────────────────────

    pub async fn get_performance_stats(&self) -> anyhow::Result<String> {
        self.client.get_performance_stats().await
    }

    pub async fn warmup_cache(&self) -> anyhow::Result<String> {
        self.client.warmup_cache().await
    }

    // ── Tool/Deploy API ───────────────────────────────────

    pub async fn execute_tool(&self, name: &str, input: &str) -> anyhow::Result<String> {
        self.client.execute_tool(name, input).await
    }

    /// 远程部署
    pub async fn deploy_to_hosts(&self, tag: &str) -> anyhow::Result<String> {
        self.client.execute_tool("edgeops_search_by_tag", &serde_json::json!({
            "tag": tag
        }).to_string()).await
    }

    // ── Status Bar 摘要 ───────────────────────────────────

    pub async fn status_bar_text(&self) -> String {
        match self.client.health_check().await {
            Ok(true) => {
                match self.get_performance_stats().await {
                    Ok(stats) => {
                        let v: serde_json::Value = serde_json::from_str(&stats).unwrap_or_default();
                        let score = v["overall_score"].as_u64().unwrap_or(0);
                        let ttft = v["ttft_ms"].as_u64().unwrap_or(0);
                        format!("CarpAI ✅ score:{}/100 ttft:{}ms", score, ttft)
                    }
                    Err(_) => "CarpAI ✅ connected".into(),
                }
            }
            Err(_) => "CarpAI ⬇ disconnected".into(),
        }
    }
}

/// 获取或初始化 CarpAI 连接
pub fn connect_carpai(addr: &str) -> Arc<RwLock<CarpAiBridge>> {
    CarpAiBridge::connect(addr)
}

/// 异步 Chat 调用 (供 UI 线程使用)
pub async fn carpai_chat(prompt: &str, model: &str) -> anyhow::Result<String> {
    let bridge = CarpAiBridge::get()
        .ok_or_else(|| anyhow::anyhow!("CarpAI not connected"))?;
    let bridge = bridge.read().await;
    bridge.chat(prompt, model).await
}

/// 异步代码质量检查
pub async fn carpai_check_errors() -> anyhow::Result<String> {
    let bridge = CarpAiBridge::get()
        .ok_or_else(|| anyhow::anyhow!("CarpAI not connected"))?;
    let bridge = bridge.read().await;
    bridge.detect_errors().await
}

/// 状态栏文本 (供 UI 渲染)
pub async fn carpai_status() -> String {
    if let Some(bridge) = CarpAiBridge::get() {
        let mut b = bridge.write().await;
        let _ = b.ensure_connected().await;
        b.status_bar_text().await
    } else {
        "CarpAI ⬇ not initialized".into()
    }
}
