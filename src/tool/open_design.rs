//! Open Design Tool — AI 驱动的界面设计与原型生成
//! Category: Design
//!
//! 集成开源工具 nexu-io/open-design (Claude Design 开源替代)
//! 按需调用，用完释放，零常驻内存开销
//!
//! 子命令:
//!   generate — 根据 prompt 生成 UI 原型/页面/PPT/Dashboard
//!   export   — 导出为 HTML/PNG/PPTX
//!   version  — 查看 Open Design 版本
//!
//! 输入 (generate):
//!   prompt:     设计描述 (中文/英文)
//!   output_dir: 输出目录 (默认 .carpai/designs/)
//!   format:     输出格式 html|png|pptx|react (默认 html)

use super::{Tool, ToolContext, ToolOutput};
use anyhow::Result;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Command;

pub struct OpenDesignTool;

impl OpenDesignTool {
    pub fn new() -> Self { Self }

    /// 查找 open-design 安装路径
    fn find_open_design_dir() -> Option<PathBuf> {
        let candidates = [
            // 项目本地
            PathBuf::from(".carpai/open-design"),
            // 用户目录
            dirs_next().join("open-design"),
            // 系统级
            PathBuf::from("/opt/open-design"),
            // pnpm 全局
            dirs_next().join(".local/share/open-design"),
        ];
        for c in &candidates {
            let pkg = c.join("package.json");
            if c.exists() && pkg.exists() { return Some(c.clone()); }
        }
        None
    }

    fn run_open_design(args: &[&str], cwd: Option<&PathBuf>) -> Result<String> {
        let dir = Self::find_open_design_dir()
            .ok_or_else(|| anyhow::anyhow!(
                "Open Design 未安装。安装: git clone https://github.com/nexu-io/open-design.git \
                 .carpai/open-design && cd .carpai/open-design && pnpm install"
            ))?;

        let mut cmd = Command::new("pnpm");
        cmd.args(args).current_dir(&dir);
        if let Some(d) = cwd { cmd.env("OD_OUTPUT_DIR", d); }

        let output = if cfg!(target_os = "windows") {
            cmd.output()
        } else {
            cmd.output()
        }?;

        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();

        if !output.status.success() {
            return Err(anyhow::anyhow!("Open Design 执行失败: {}\n{}", stderr, stdout));
        }
        Ok(format!("{}{}", stdout, stderr).trim().to_string())
    }
}

#[derive(Deserialize)]
struct OpenDesignInput {
    action: String,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    output_dir: Option<String>,
    #[serde(default)]
    format: Option<String>,
}

#[async_trait]
impl Tool for OpenDesignTool {
    fn name(&self) -> &str { "open_design" }

    fn description(&self) -> &str {
        "AI-powered UI design tool. Generate web prototypes, dashboards, PPTs, \
         and brand systems from text descriptions. Powered by Open Design \
         (nexu-io/open-design). Actions: generate | export | version"
    }

    fn input_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["generate", "export", "version"],
                    "description": "操作类型: generate(生成设计), export(导出), version(版本)"
                },
                "prompt": {
                    "type": "string",
                    "description": "设计描述，如'生成智慧城市Dashboard原型'"
                },
                "output_dir": {
                    "type": "string",
                    "description": "输出目录，默认 .carpai/designs/"
                },
                "format": {
                    "type": "string",
                    "enum": ["html", "png", "pptx", "react"],
                    "description": "输出格式，默认 html"
                }
            },
            "required": ["action"]
        })
    }

    fn aliases(&self) -> &[&str] { &["design", "ui_generate", "prototype"] }

    fn is_enabled(&self) -> bool {
        // 按需: 有 open-design 仓库才算可用
        Self::find_open_design_dir().is_some()
    }

    async fn execute(&self, input: Value, _ctx: ToolContext) -> Result<ToolOutput> {
        let params: OpenDesignInput = serde_json::from_value(input)?;

        let output = match params.action.as_str() {
            "version" => {
                match Self::run_open_design(&["tools-dev", "--version"], None) {
                    Ok(v) => format!("Open Design version: {}", v),
                    Err(e) => format!("Open Design 不可用: {}", e),
                }
            }

            "generate" => {
                let prompt = params.prompt.as_deref().unwrap_or("A modern dashboard");
                let out = params.output_dir.as_deref().unwrap_or(".carpai/designs");
                let fmt = params.format.as_deref().unwrap_or("html");
                let out_path = PathBuf::from(out);
                std::fs::create_dir_all(&out_path)?;

                match Self::run_open_design(
                    &["tools-dev", "generate", "--prompt", prompt, "--format", fmt],
                    Some(&out_path),
                ) {
                    Ok(result) => format!("✅ 设计已生成: {}\n{}", out, result),
                    Err(e) => format!("❌ 生成失败: {}", e),
                }
            }

            "export" => {
                let out = params.output_dir.as_deref().unwrap_or(".carpai/designs");
                let fmt = params.format.as_deref().unwrap_or("html");
                let out_path = PathBuf::from(out);
                std::fs::create_dir_all(&out_path)?;

                match Self::run_open_design(
                    &["tools-dev", "export", "--format", fmt, "--out", out],
                    Some(&out_path),
                ) {
                    Ok(result) => format!("✅ 已导出到 {}: {}", out, result),
                    Err(e) => format!("❌ 导出失败: {}", e),
                }
            }

            other => format!("未知操作: {}。支持: generate | export | version", other),
        };

        Ok(ToolOutput {
            output,
            title: Some(format!("Open Design — {}", params.action)),
            metadata: None,
            images: vec![],
        })
    }
}

/// 辅助函数，等价于 dirs::home_dir().unwrap_or_default()
fn dirs_next() -> PathBuf {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .map(PathBuf::from)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_open_design_version() {
        let tool = OpenDesignTool::new();
        assert_eq!(tool.name(), "open_design");
        assert!(tool.aliases().contains(&"design"));
    }

    #[test]
    fn test_find_open_design_dir_none() {
        // Without installing, should gracefully return None
        let dir = OpenDesignTool::find_open_design_dir();
        // May or may not exist on this machine
        if let Some(d) = &dir {
            assert!(d.exists());
        }
    }
}
