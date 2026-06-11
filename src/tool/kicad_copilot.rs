//! KiCad Copilot — 硬件电路智能助手 (CarpAI 内置 LLM, 零新依赖)
//! Category: Hardware/EDA
//!
//! 替代独立 KiCad Copilot MCP 服务: 直接读取 KiCad 原理图/PCB 文件
//! (S-expression 文本格式), 用 CarpAI 现有 InferenceRouter 做 LLM 分析。
//!
//! 零额外内存、零新进程。与 open_design 同级: Tool 注册 + 用完释放。
//!
//! 子命令:
//!   analyze  — 分析原理图/PCB, 回答电路问题
//!   check    — 检查连接关系和设计规则
//!   bom      — 生成 BOM 物料清单

use super::{Tool, ToolContext, ToolOutput};
use anyhow::Result;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::Path;

use crate::rest_llm::InferenceRouter;

pub struct KiCadCopilotTool;

impl KiCadCopilotTool {
    pub fn new() -> Self { Self }

    fn read_sch_files(dir: &Path) -> Vec<(String, String)> {
        let mut files = Vec::new();
        if let Ok(entries) = std::fs::read_dir(dir) {
            for e in entries.filter_map(|e| e.ok()) {
                let n = e.file_name().to_string_lossy().to_string();
                if n.ends_with(".sch") || n.ends_with(".kicad_pcb") {
                    if let Ok(content) = std::fs::read_to_string(e.path()) {
                        let preview: String = content.lines().take(300).collect::<Vec<_>>().join("\n");
                        files.push((n, preview));
                    }
                }
            }
        }
        files
    }
}

#[derive(Deserialize)]
struct CopilotInput {
    question: String,
    #[serde(default)]
    project_dir: Option<String>,
    #[serde(default)]
    action: Option<String>,
}

#[async_trait]
impl Tool for KiCadCopilotTool {
    fn name(&self) -> &str { "kicad_copilot" }
    fn description(&self) -> &str {
        "AI circuit design assistant. Analyze KiCad schematics, check connections, \
         generate BOM. Reads .sch/.kicad_pcb directly (zero new deps). \
         Actions: analyze | check | bom"
    }
    fn input_schema(&self) -> Value { json!({
        "type":"object","properties":{
            "question":{"type":"string","description":"电路问题/分析请求"},
            "project_dir":{"type":"string","description":"KiCad 项目目录"},
            "action":{"type":"string","enum":["analyze","check","bom"]}
        },"required":["question"]
    })}
    fn aliases(&self) -> &[&str] { &["pcb_copilot", "hw_ai", "circuit_ai"] }

    async fn execute(&self, input: Value, _ctx: ToolContext) -> Result<ToolOutput> {
        let params: CopilotInput = serde_json::from_value(input)?;
        let dir = Path::new(params.project_dir.as_deref().unwrap_or("."));
        let action = params.action.as_deref().unwrap_or("analyze");
        let question = &params.question;

        // 读取项目文件
        let files = Self::read_sch_files(dir);
        if files.is_empty() {
            return Ok(ToolOutput {
                output: "未找到 .sch 或 .kicad_pcb 文件".into(),
                title: Some("KiCad Copilot".into()),
                metadata: None, images: vec![],
            });
        }

        // 构建上下文
        let file_context: String = files.iter()
            .map(|(n, c)| format!("=== {n} ===\n{c}\n"))
            .collect::<Vec<_>>().join("\n");

        let persona = match action {
            "check" => "你是一个硬件电路审查工程师。检查连接关系、电源网络、信号完整性。只报告发现的问题。",
            "bom"   => "你是一个电子元件工程师。从原理图中提取所有元件，生成 BOM 清单。按 位号/型号/封装/数量 列出。",
            _       => "你是一个资深的硬件电路设计专家。根据原理图回答问题，分析电路功能。",
        };

        let prompt = format!(
            "项目文件:\n{file_context}\n\n问题: {question}\n\n请简要回答（300字以内）。{action_hint}",
            file_context = file_context.chars().take(8000).collect::<String>(),
            question = question,
            action_hint = if action == "bom" { "输出 BOM 清单。" } else { "" },
        );

        let router = InferenceRouter::new(vec![], "deepseek-chat");
        let answer = router.chat_completion(&prompt, persona).await
            .unwrap_or_else(|_| "LLM 调用失败，请检查模型配置".into());

        Ok(ToolOutput {
            output: answer,
            title: Some(format!("KiCad Copilot — {}", action)),
            metadata: Some(json!({"files_analyzed": files.len()})),
            images: vec![],
        })
    }
}
