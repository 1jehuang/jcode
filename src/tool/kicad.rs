//! KiCad EDA 工具 — PCB 设计与原理图分析
//! Category: Hardware/EDA
//!
//! 集成开源 EDA 工具 KiCad 的命令行接口 (kicad-cli)
//! 子进程调用，用完释放，零常驻内存
//!
//! 子命令:
//!   export_schematic — 导出原理图为 PDF/SVG
//!   export_pcb       — 导出 PCB 为 Gerber/SVG
//!   check_drc        — 运行设计规则检查 (DRC)
//!   version          — 查看 KiCad 版本

use super::{Tool, ToolContext, ToolOutput};
use anyhow::Result;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Command;

pub struct KiCadTool;

impl KiCadTool {
    pub fn new() -> Self { Self }

    fn find_project(dir: &str) -> Option<PathBuf> {
        for entry in std::fs::read_dir(dir).ok()? {
            let e = entry.ok()?;
            let name = e.file_name().to_string_lossy().to_string();
            if name.ends_with(".kicad_pro") { return Some(e.path()); }
        }
        None
    }

    fn check_available() -> bool {
        Command::new("kicad-cli").arg("version")
            .output().map(|o| o.status.success()).unwrap_or(false)
    }
}

#[derive(Deserialize)]
struct KiCadInput {
    action: String,
    #[serde(default)]
    project_dir: Option<String>,
    #[serde(default)]
    output_dir: Option<String>,
    #[serde(default)]
    format: Option<String>,
}

#[async_trait]
impl Tool for KiCadTool {
    fn name(&self) -> &str { "kicad" }
    fn description(&self) -> &str {
        "Open-source PCB design via KiCad CLI. Export schematics, generate Gerber \
         files, run DRC checks. kicad-cli must be in PATH. \
         Actions: export_schematic | export_pcb | check_drc | version"
    }
    fn input_schema(&self) -> Value { json!({
        "type":"object","properties":{
            "action":{"type":"string","enum":["export_schematic","export_pcb","check_drc","version"]},
            "project_dir":{"type":"string","description":"KiCad project directory (contains .kicad_pro)"},
            "output_dir":{"type":"string","description":"Output dir, default .carpai/pcb/"},
            "format":{"type":"string","enum":["pdf","svg","gerber"],"description":"Export format, default svg"}
        },"required":["action"]
    })}
    fn aliases(&self) -> &[&str] { &["pcb", "eda", "gerber"] }

    async fn execute(&self, input: Value, _ctx: ToolContext) -> Result<ToolOutput> {
        let params: KiCadInput = serde_json::from_value(input)?;

        let output = match params.action.as_str() {
            "version" => Self::check_available().to_string().into(),
            "check_drc" => {
                let dir = params.project_dir.as_deref().unwrap_or(".");
                match Self::find_project(dir) {
                    Some(proj) => {
                        let name = proj.file_stem().unwrap_or_default().to_string_lossy();
                        match Command::new("kicad-cli")
                            .args(["drc", "-o", &format!("{}/drc.rpt", dir), &format!("{}.kicad_pro", name)])
                            .current_dir(dir).output() {
                                Ok(o) => String::from_utf8_lossy(&if o.status.success() {&o.stdout}else{&o.stderr}).to_string(),
                                Err(e) => format!("DRC 失败: {}", e),
                            }
                    }
                    None => "未找到 .kicad_pro 项目文件".into(),
                }
            }
            "export_schematic" => {
                let dir = params.project_dir.as_deref().unwrap_or(".");
                let fmt = params.format.as_deref().unwrap_or("svg");
                let out = params.output_dir.as_deref().unwrap_or(".carpai/pcb");
                std::fs::create_dir_all(out)?;
                match Self::find_project(dir) {
                    Some(proj) => {
                        let name = proj.file_stem().unwrap_or_default().to_string_lossy();
                        match Command::new("kicad-cli")
                            .args(["sch", "export", fmt, "-o", &format!("{}/{}.{}", out, name, fmt), &format!("{}.kicad_sch", name)])
                            .current_dir(dir).output() {
                                Ok(o) if o.status.success() => format!("✅ 已导出: {}/{}.{}", out, name, fmt),
                                Ok(o) => format!("❌ 导出失败: {}", String::from_utf8_lossy(&o.stderr)),
                                Err(e) => format!("❌ {}", e),
                            }
                    }
                    None => "未找到 KiCad 项目".into(),
                }
            }
            "export_pcb" => {
                let dir = params.project_dir.as_deref().unwrap_or(".");
                let fmt = params.format.as_deref().unwrap_or("gerber");
                let out = params.output_dir.as_deref().unwrap_or(".carpai/pcb");
                std::fs::create_dir_all(out)?;
                match Self::find_project(dir) {
                    Some(proj) => {
                        let name = proj.file_stem().unwrap_or_default().to_string_lossy();
                        match Command::new("kicad-cli")
                            .args(["pcb", "export", fmt, "-o", &format!("{}/{}", out, name), &format!("{}.kicad_pcb", name)])
                            .current_dir(dir).output() {
                                Ok(o) if o.status.success() => format!("✅ Gerber 已导出: {}/{}", out, name),
                                Ok(o) => format!("❌: {}", String::from_utf8_lossy(&o.stderr)),
                                Err(e) => format!("❌ {}", e),
                            }
                    }
                    None => "未找到 KiCad 项目".into(),
                }
            }
            _ => "未知操作: export_schematic|export_pcb|check_drc|version".into(),
        };

        Ok(ToolOutput { output, title: Some("KiCad EDA".into()), metadata: None, images: vec![] })
    }
}
