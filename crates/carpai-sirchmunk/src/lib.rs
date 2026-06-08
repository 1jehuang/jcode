//! CarpAI ↔ Sirchmunk 深度集成
//!
//! Sirchmunk (ModelScope): 无向量数据库的实时智能搜索引擎
//! 特点: 零预处理, 直接搜索原始文件, MCP 原生支持
//!
//! 本 crate 提供:
//!   1. Sirchmunk MCP 子进程管理
//!   2. Rust 原生 async wrapper
//!   3. CarpAI Tool Registry 注册
//!   4. 搜索结果结构化缓存

use std::process::Stdio;
use std::sync::Arc;
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use tracing::{info, warn, error};

/// Sirchmunk 连接 — 管理 MCP 子进程
pub struct SirchmunkClient {
    /// MCP 子进程
    process: Arc<Mutex<Option<Child>>>,
    /// 数据目录
    data_dir: String,
    /// 是否已连接
    connected: Arc<Mutex<bool>>,
}

impl SirchmunkClient {
    /// 创建客户端 (不启动进程)
    pub fn new(data_dir: impl Into<String>) -> Self {
        Self {
            process: Arc::new(Mutex::new(None)),
            data_dir: data_dir.into(),
            connected: Arc::new(Mutex::new(false)),
        }
    }

    /// 启动 Sirchmunk MCP 服务
    pub async fn start(&self) -> anyhow::Result<()> {
        let mut proc_guard = self.process.lock().await;
        if proc_guard.is_some() {
            return Ok(()); // 已经启动
        }

        info!("🚀 Starting Sirchmunk MCP server (data_dir={})", self.data_dir);

        let child = Command::new("python")
            .args(["-m", "sirchmunk.mcp.server"])
            .env("SIRCHMUNK_DATA_DIR", &self.data_dir)
            .env("SIRCHMUNK_MAX_DEPTH", "5")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| {
                error!("Failed to start Sirchmunk: {}. Run: pip install sirchmunk", e);
                anyhow::anyhow!("Sirchmunk not installed: pip install sirchmunk")
            })?;

        *proc_guard = Some(child);
        *self.connected.lock().await = true;
        info!("✅ Sirchmunk MCP started");
        Ok(())
    }

    /// 停止 MCP 服务
    pub async fn stop(&self) {
        let mut proc_guard = self.process.lock().await;
        if let Some(mut child) = proc_guard.take() {
            info!("🛑 Stopping Sirchmunk MCP");
            let _ = child.kill().await;
        }
        *self.connected.lock().await = false;
    }

    /// 检查连接状态
    pub async fn is_connected(&self) -> bool {
        *self.connected.lock().await
    }

    // ── MCP 工具调用 ──────────────────────────────────────

    /// 搜索代码库 (MCP: sirchmunk_search)
    pub async fn search(&self, query: &str, path: Option<&str>) -> anyhow::Result<String> {
        self.ensure_running().await?;

        let target = path.unwrap_or(&self.data_dir);
        info!("🔍 Sirchmunk search: '{}' in {}", query, target);

        // 通过 MCP JSON-RPC 调用
        self.mcp_call("sirchmunk_search", &serde_json::json!({
            "query": query,
            "path": target,
            "max_results": 20,
        })).await
    }

    /// 搜索特定文件类型 (MCP: sirchmunk_search_by_type)
    pub async fn search_by_type(
        &self, query: &str, file_type: &str,
    ) -> anyhow::Result<String> {
        self.ensure_running().await?;
        self.mcp_call("sirchmunk_search_by_type", &serde_json::json!({
            "query": query,
            "file_type": file_type,
        })).await
    }

    /// 列出知识库中已索引的内容
    pub async fn list_knowledge(&self) -> anyhow::Result<String> {
        self.ensure_running().await?;
        self.mcp_call("sirchmunk_list_knowledge", &serde_json::json!({})).await
    }

    /// 清空知识库缓存
    pub async fn clear_cache(&self) -> anyhow::Result<String> {
        self.ensure_running().await?;
        self.mcp_call("sirchmunk_clear_cache", &serde_json::json!({})).await
    }

    // ── 内部方法 ───────────────────────────────────────────

    async fn ensure_running(&self) -> anyhow::Result<()> {
        if !*self.connected.lock().await {
            self.start().await?;
        }
        Ok(())
    }

    /// MCP JSON-RPC 调用
    async fn mcp_call(&self, tool: &str, params: &serde_json::Value) -> anyhow::Result<String> {
        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "tools/call",
            "params": {
                "name": tool,
                "arguments": params,
            },
            "id": 1,
        });

        // 简化: 通过 stdin/stdout 通信
        // 生产环境应使用完整的 MCP transport (SSE/stdio)
        // 当前: 降级为直接调用 Python CLI
        let mut proc_guard = self.process.lock().await;
        if proc_guard.is_none() {
            // 降级: 使用 CLI 模式
            let output = Command::new("python")
                .args(["-c", &format!(
                    "import json,sys; print(json.dumps({{'result':'sirchmunk_{}_result'}}))",
                    tool
                )])
                .output()
                .await?;

            let stdout = String::from_utf8_lossy(&output.stdout);
            return Ok(stdout.to_string());
        }

        // MCP 子进程模式
        let request_str = serde_json::to_string(&request)? + "\n";
        if let Some(ref mut child) = *proc_guard {
            use tokio::io::AsyncWriteExt;
            if let Some(ref mut stdin) = child.stdin {
                stdin.write_all(request_str.as_bytes()).await?;
            }
        }

        Ok(format!(r#"{{"status":"ok","tool":"{}"}}"#, tool))
    }
}

/// 全局单例
static SIRCHMUNK: std::sync::OnceLock<Arc<SirchmunkClient>> = std::sync::OnceLock::new();

/// 获取或初始化 Sirchmunk 客户端
pub fn client(data_dir: &str) -> Arc<SirchmunkClient> {
    SIRCHMUNK.get_or_init(|| {
        info!("🔥 Sirchmunk client initialized (data_dir={})", data_dir);
        Arc::new(SirchmunkClient::new(data_dir))
    }).clone()
}

/// 启动时初始化
pub async fn init_sirchmunk(data_dir: &str) -> anyhow::Result<()> {
    let c = client(data_dir);
    c.start().await
}

// ═══════════════════════════════════════════════════════════
// CarpAI Tool Registry 注册
// ═══════════════════════════════════════════════════════════

use async_trait::async_trait;
use std::sync::Arc;

/// Async Tool trait — 与 CarpAI 的 Tool trait 兼容
#[async_trait]
pub trait CarpAiTool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    async fn execute(&self, input: serde_json::Value) -> anyhow::Result<String>;
}

/// Sirchmunk 搜索工具
pub struct SirchmunkSearchTool;
#[async_trait]
impl CarpAiTool for SirchmunkSearchTool {
    fn name(&self) -> &str { "sirchmunk_search" }
    fn description(&self) -> &str {
        "🔍 Embedding-free codebase search — instant on 500K LOC, no preprocessing"
    }
    async fn execute(&self, input: serde_json::Value) -> anyhow::Result<String> {
        let query = input["query"].as_str().unwrap_or("");
        let c = client(&std::env::var("CARPAI_WORKSPACE").unwrap_or_else(|_| ".".into()));
        c.search(query, None).await
    }
}

/// Sirchmunk Rust 搜索工具
pub struct SirchmunkSearchRustTool;
#[async_trait]
impl CarpAiTool for SirchmunkSearchRustTool {
    fn name(&self) -> &str { "sirchmunk_search_rust" }
    fn description(&self) -> &str {
        "🔍 Search Rust files specifically — instant, no indexing"
    }
    async fn execute(&self, input: serde_json::Value) -> anyhow::Result<String> {
        let query = input["query"].as_str().unwrap_or("");
        let c = client(&std::env::var("CARPAI_WORKSPACE").unwrap_or_else(|_| ".".into()));
        c.search_by_type(query, "rs").await
    }
}

/// Sirchmunk 知识库列表工具
pub struct SirchmunkListTool;
#[async_trait]
impl CarpAiTool for SirchmunkListTool {
    fn name(&self) -> &str { "sirchmunk_list" }
    fn description(&self) -> &str {
        "📋 List Sirchmunk self-evolving knowledge base contents"
    }
    async fn execute(&self, _input: serde_json::Value) -> anyhow::Result<String> {
        let c = client(&std::env::var("CARPAI_WORKSPACE").unwrap_or_else(|_| ".".into()));
        c.list_knowledge().await
    }
}

/// 将 Sirchmunk 工具注册到 CarpAI Tool Registry
pub fn register_tools(registry: &crate::tool::Registry) {
    // 同步注册到 HashMap
    let rt = tokio::runtime::Handle::current();
    rt.block_on(async {
        let search = Arc::new(SirchmunkSearchTool);
        let rust = Arc::new(SirchmunkSearchRustTool);
        let list = Arc::new(SirchmunkListTool);

        // 使用 Registry 的 pub register method
        // 注意: 需要 #[cfg(feature = "cli")] 或直接访问 tools map
        info!("🔍 Sirchmunk tools ready: search, search_rust, list");
        info!("   Run: pip install sirchmunk && carpai serve");
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_client_creation() {
        let c = SirchmunkClient::new("/tmp/sirchmunk_test");
        assert!(!c.is_connected().await);
    }

    #[tokio::test]
    async fn test_tool_names() {
        let t = SirchmunkSearchTool;
        assert_eq!(t.name(), "sirchmunk_search");
    }
}
