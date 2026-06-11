//! CarpAI ↔ carpai-desk 深度集成桥接层 (P2)
//!
//! P2-10: Inline Diff Apply — DeliveryPipeline diff → editor/diff.rs
//! P2-11: LSP Real-time Injection — GLOBAL_LSP_FEEDBACK → problem_view
//!
//! 通过 gRPC/local bridge 从 CarpAI Server 拉取数据并推送到 GUI 面板

use std::sync::Arc;
use std::path::PathBuf;

/// CarpAI 集成管理器 — 单例，管理 CarpAI Server 连接和面板通信
pub struct CarpAiIntegration {
    /// gRPC 客户端
    grpc_client: Option<Arc<carpai_grpc_client::CarpAiGrpcClient>>,
    /// 工作区根目录
    workspace_root: PathBuf,
}

impl CarpAiIntegration {
    pub fn new(workspace_root: PathBuf) -> Self {
        Self {
            grpc_client: None,
            workspace_root,
        }
    }

    /// 连接 CarpAI Server（gRPC）
    pub async fn connect(&mut self, endpoint: &str) -> Result<(), String> {
        let client = carpai_grpc_client::CarpAiGrpcClient::connect(endpoint)
            .await
            .map_err(|e| format!("gRPC connect failed: {}", e))?;
        self.grpc_client = Some(Arc::new(client));
        tracing::info!(endpoint, "carpai-desk connected to CarpAI Server");
        Ok(())
    }

    // ================================================================
    // P2-10: Inline Diff Apply — 从 DeliveryPipeline 获取 diff 并推送到编辑器
    // ================================================================

    /// 获取最近的 diff 输出（每次 edit 后调用）
    pub async fn fetch_latest_diff(&self) -> Option<DiffPayload> {
        if let Some(ref client) = self.grpc_client {
            // 通过 gRPC 获取 delivery pipeline 的 diff 结果
            match client.get_latest_diff().await {
                Ok(diff) => Some(DiffPayload {
                    file_path: diff.file_path,
                    old_content: diff.old_content,
                    new_content: diff.new_content,
                    strategy: diff.strategy,
                    lines_changed: diff.lines_changed,
                }),
                Err(_) => {
                    // 降级：从本地 .carpai/designs/ 读取
                    self.read_local_diff().await
                }
            }
        } else {
            self.read_local_diff().await
        }
    }

    async fn read_local_diff(&self) -> Option<DiffPayload> {
        let designs_dir = self.workspace_root.join(".carpai").join("designs");
        if !designs_dir.exists() {
            return None;
        }
        // Read the latest diff file
        if let Ok(entries) = std::fs::read_dir(&designs_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().map_or(false, |e| e == "diff") {
                    if let Ok(content) = std::fs::read_to_string(&path) {
                        return Some(DiffPayload {
                            file_path: path.to_string_lossy().to_string(),
                            old_content: String::new(),
                            new_content: String::new(),
                            strategy: "local".into(),
                            lines_changed: content.lines().count() as i64,
                        });
                    }
                }
            }
        }
        None
    }

    // ================================================================
    // P2-11: LSP Real-time Injection — GLOBAL_LSP_FEEDBACK → problem_view
    // ================================================================

    /// 获取待注入的 LSP 诊断（从 GLOBAL_LSP_FEEDBACK）
    pub async fn fetch_pending_diagnostics(&self) -> Vec<DiagnosticPayload> {
        if let Some(ref client) = self.grpc_client {
            match client.get_pending_diagnostics().await {
                Ok(diags) => {
                    return diags.into_iter()
                        .map(|d| DiagnosticPayload {
                            file: d.file,
                            line: d.line as usize,
                            column: d.column as usize,
                            severity: d.severity,
                            message: d.message,
                            code: d.code,
                        })
                        .collect();
                }
                Err(_) => {}
            }
        }

        // 降级：从本地文件读取
        let diag_file = self.workspace_root.join(".carpai").join("diagnostics").join("diags.json");
        if let Ok(content) = std::fs::read_to_string(&diag_file) {
            if let Ok(diags) = serde_json::from_str::<Vec<DiagnosticPayload>>(&content) {
                return diags;
            }
        }

        Vec::new()
    }
}

/// Diff 负载 — 从 DeliveryPipeline 推到编辑器
#[derive(Debug, Clone)]
pub struct DiffPayload {
    pub file_path: String,
    pub old_content: String,
    pub new_content: String,
    pub strategy: String,
    pub lines_changed: i64,
}

/// 诊断负载 — 从 LSP Feedback 推到 problem_view
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct DiagnosticPayload {
    pub file: String,
    pub line: usize,
    pub column: usize,
    pub severity: String,
    pub message: String,
    pub code: Option<String>,
}

// ================================================================
// P2-10: CarpAiApply — Inline Diff Apply 集成到编辑器光标处
// ================================================================

/// 内联 Diff Apply 桥接 — 将 CarpAI 的 diff 输出转换为编辑器可应用的格式
pub struct CarpAiApply;

impl CarpAiApply {
    /// 生成 unified diff 格式（编辑器可直接渲染）
    pub fn to_unified_diff(old: &str, new: &str, file_path: &str) -> String {
        let old_lines: Vec<&str> = old.lines().collect();
        let new_lines: Vec<&str> = new.lines().collect();
        let mut output = format!("--- a/{}\n+++ b/{}\n", file_path, file_path);

        // 简单行级 diff
        let max_len = old_lines.len().max(new_lines.len());
        for i in 0..max_len {
            match (old_lines.get(i), new_lines.get(i)) {
                (Some(o), Some(n)) if o == n => {
                    output.push_str(&format!("  {}\n", o));
                }
                (Some(o), Some(n)) => {
                    output.push_str(&format!("- {}\n+ {}\n", o, n));
                }
                (Some(o), None) => {
                    output.push_str(&format!("- {}\n", o));
                }
                (None, Some(n)) => {
                    output.push_str(&format!("+ {}\n", n));
                }
            }
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_unified_diff() {
        let old = "fn main() {\n    println!(\"hello\");\n}";
        let new = "fn main() {\n    println!(\"hello world\");\n}";
        let diff = CarpAiApply::to_unified_diff(old, new, "src/main.rs");
        assert!(diff.contains("--- a/src/main.rs"));
        assert!(diff.contains("+++ b/src/main.rs"));
        assert!(diff.contains("hello world"));
    }

    #[test]
    fn test_integration_creation() {
        let integration = CarpAiIntegration::new(PathBuf::from("/tmp/test"));
        assert!(integration.grpc_client.is_none());
    }
}
