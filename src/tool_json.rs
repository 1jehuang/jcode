//! ToolJson Convention — 对标 CLI-Anything Agent-first JSON 输出
//!
//! 统一所有 CarpAI 工具的 JSON 输出约定:
//!   ① ToolOutputJson 包装器: 任何 ToolOutput → 标准 JSON (text + metadata)
//!   ② to_agent_json(): Agent 消费的结构化格式
//!   ③ to_human_text(): 人可读格式
//!   ④ JsonConvention trait: 工具实现者一键获得 --json 能力
//!
//! 对标 CLI-Anything (HKUDS 10K⭐):
//!   每条命令内置 --json flag，输出机器可读 JSON
//!   CarpAI 所有工具现在也输出统一 JSON 结构

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// 统一 JSON 输出结构 — 所有 CarpAI 工具的 Agent 消费格式
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolOutputJson {
    /// 工具名称
    pub tool: String,
    /// 执行是否成功
    pub success: bool,
    /// 人类可读摘要 (1 行)
    pub summary: String,
    /// 结构化数据 (工具特定)
    pub data: serde_json::Value,
    /// 执行时间 (毫秒)
    pub duration_ms: u64,
    /// 可选: 下一步建议
    pub next_action: Option<String>,
    /// 可选: 错误码
    pub exit_code: Option<i32>,
    /// 可选: 诊断信息
    pub diagnostics: Vec<String>,
    /// 可选: 输出统计
    pub stats: Option<OutputStats>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutputStats {
    pub lines: Option<usize>,
    pub bytes: Option<usize>,
    pub files_touched: Option<usize>,
    pub items_count: Option<usize>,
}

impl ToolOutputJson {
    /// 从 ToolOutput 构造 (metadata 优先)
    pub fn from_tool_output(
        tool_name: &str,
        output_text: &str,
        metadata: Option<&serde_json::Value>,
        duration_ms: u64,
        success: bool,
    ) -> Self {
        let summary = output_text.lines().next().unwrap_or(output_text).to_string();
        let data = metadata.cloned().unwrap_or(serde_json::Value::Null);

        Self {
            tool: tool_name.to_string(),
            success,
            summary,
            data,
            duration_ms,
            next_action: None,
            exit_code: None,
            diagnostics: Vec::new(),
            stats: None,
        }
    }

    /// Agent 可直接解析的 JSON string
    pub fn to_agent_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| r#"{"error":"serialization failed"}"#.into())
    }

    /// 人类可读的多行文本
    pub fn to_human_text(&self) -> String {
        let mut text = format!("[{}] {}\n  Summary: {}", 
            if self.success { "✅" } else { "❌" },
            self.tool, self.summary);
        if let Some(code) = self.exit_code {
            text.push_str(&format!("\n  Exit: {}", code));
        }
        text.push_str(&format!("\n  Duration: {}ms", self.duration_ms));
        if let Some(stats) = &self.stats {
            if let Some(n) = stats.lines { text.push_str(&format!("\n  Lines: {}", n)); }
            if let Some(n) = stats.bytes { text.push_str(&format!("\n  Bytes: {}", n)); }
            if let Some(n) = stats.files_touched { text.push_str(&format!("\n  Files: {}", n)); }
        }
        if let Some(ref next) = self.next_action {
            text.push_str(&format!("\n  → Next: {}", next));
        }
        text
    }

    // ── Builder methods ──

    pub fn with_exit_code(mut self, code: i32) -> Self {
        self.exit_code = Some(code);
        self
    }

    pub fn with_next_action(mut self, action: &str) -> Self {
        self.next_action = Some(action.to_string());
        self
    }

    pub fn with_diagnostics(mut self, diags: Vec<String>) -> Self {
        self.diagnostics = diags;
        self
    }

    pub fn with_stats(mut self, stats: OutputStats) -> Self {
        self.stats = Some(stats);
        self
    }
}

// ── JsonConvention Trait — 一键获得 --json + --help 能力 ──

/// 实现此 trait 的工具自动获得 JSON 输出能力
pub trait JsonConvention {
    /// 工具名称
    fn tool_name(&self) -> &str;

    /// 工具结果转换为 ToolOutputJson
    fn to_json_output(
        &self,
        output_text: &str,
        metadata: Option<&serde_json::Value>,
        duration_ms: u64,
        success: bool,
    ) -> ToolOutputJson {
        ToolOutputJson::from_tool_output(
            self.tool_name(), output_text, metadata, duration_ms, success,
        )
    }

    /// --help 自描述 (对标 CLI-Anything)
    fn help_json(&self) -> serde_json::Value {
        serde_json::json!({
            "tool": self.tool_name(),
            "features": ["--json output", "--help discovery"],
            "convention": "ToolJson v1.0",
            "protocol": "carpai-tool-json",
        })
    }
}

// ── 全局转换器 — 从内部 ToolResponse → 标准 ToolOutputJson ──

pub fn tool_response_to_json(
    tool_name: &str,
    output: &str,
    data: Option<&serde_json::Value>,
    duration_ms: u64,
    success: bool,
    exit_code: Option<i32>,
) -> ToolOutputJson {
    let mut tj = ToolOutputJson::from_tool_output(tool_name, output, data, duration_ms, success);
    if let Some(code) = exit_code {
        tj = tj.with_exit_code(code);
    }
    tj
}

// ── Agent 消费侧: 解析 JSON 并调度下一步 ──

#[derive(Debug, Clone)]
pub struct JsonResultDispatcher {
    /// 最近 N 个工具的 JSON 输出历史
    pub history: Vec<ToolOutputJson>,
}

impl JsonResultDispatcher {
    pub fn new() -> Self {
        Self { history: Vec::new() }
    }

    /// 记录一个工具的 JSON 输出
    pub fn record(&mut self, json: ToolOutputJson) {
        self.history.push(json);
        // 保留最近 50 条
        if self.history.len() > 50 {
            self.history.remove(0);
        }
    }

    /// 查询最近 N 次工具调用成功率
    pub fn success_rate(&self, n: usize) -> f64 {
        let slice = &self.history[self.history.len().saturating_sub(n)..];
        if slice.is_empty() { return 1.0; }
        let success = slice.iter().filter(|t| t.success).count();
        success as f64 / slice.len() as f64
    }

    /// 最近 N 次调用的平均耗时
    pub fn avg_duration_ms(&self, n: usize) -> f64 {
        let slice = &self.history[self.history.len().saturating_sub(n)..];
        if slice.is_empty() { return 0.0; }
        slice.iter().map(|t| t.duration_ms as f64).sum::<f64>() / slice.len() as f64
    }

    /// 查找最近一次特定工具的输出
    pub fn last_output_of(&self, tool_name: &str) -> Option<&ToolOutputJson> {
        self.history.iter().rev().find(|t| t.tool == tool_name)
    }
}

impl Default for JsonResultDispatcher {
    fn default() -> Self { Self::new() }
}

// ── 全局单例 ──

use std::sync::{Arc, Mutex, OnceLock};

static JSON_DISPATCHER: OnceLock<Arc<Mutex<JsonResultDispatcher>>> = OnceLock::new();

pub fn global_dispatcher() -> &'static Arc<Mutex<JsonResultDispatcher>> {
    JSON_DISPATCHER.get_or_init(|| Arc::new(Mutex::new(JsonResultDispatcher::new())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_json_roundtrip() {
        let tj = ToolOutputJson {
            tool: "bash".into(),
            success: true,
            summary: "cargo check passed".into(),
            data: serde_json::json!({"exit_code": 0}),
            duration_ms: 150,
            next_action: None,
            exit_code: Some(0),
            diagnostics: vec![],
            stats: Some(OutputStats { lines: Some(42), bytes: Some(1024), files_touched: None, items_count: None }),
        };

        let json_str = tj.to_agent_json();
        let parsed: ToolOutputJson = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed.tool, "bash");
        assert!(parsed.success);
        assert_eq!(parsed.exit_code, Some(0));
        assert!(parsed.to_human_text().contains("✅"));
    }

    #[test]
    fn test_dispatcher_success_rate() {
        let mut d = JsonResultDispatcher::new();
        d.record(ToolOutputJson {
            tool: "bash".into(), success: true, summary: "ok".into(),
            data: serde_json::Value::Null, duration_ms: 100,
            next_action: None, exit_code: None, diagnostics: vec![], stats: None,
        });
        d.record(ToolOutputJson {
            tool: "bash".into(), success: false, summary: "fail".into(),
            data: serde_json::Value::Null, duration_ms: 200,
            next_action: None, exit_code: Some(1), diagnostics: vec![], stats: None,
        });
        assert!((d.success_rate(2) - 0.5).abs() < 0.01);
    }

    #[test]
    fn test_last_output_of() {
        let mut d = JsonResultDispatcher::new();
        d.record(ToolOutputJson {
            tool: "read".into(), success: true, summary: "file read".into(),
            data: serde_json::json!({"lines": 10}), duration_ms: 50,
            next_action: None, exit_code: None, diagnostics: vec![], stats: None,
        });
        let last = d.last_output_of("read");
        assert!(last.is_some());
        assert_eq!(last.unwrap().data["lines"], 10);
    }

    #[test]
    fn test_json_convention_trait() {
        struct TestTool;
        impl JsonConvention for TestTool {
            fn tool_name(&self) -> &str { "test_tool" }
        }
        let tool = TestTool;
        let json = tool.to_json_output("done", None, 42, true);
        assert_eq!(json.tool, "test_tool");
        assert_eq!(json.duration_ms, 42);
        let help = tool.help_json();
        assert_eq!(help["tool"], "test_tool");
    }
}
