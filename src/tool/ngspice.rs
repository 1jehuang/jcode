//! Ngspice 电路仿真工具
//! Category: Hardware/EDA
//!
//! 集成开源 SPICE 仿真器 Ngspice，命令行调用，用完释放
//!
//! 子命令:
//!   simulate — 运行 SPICE 网表仿真
//!   check    — 检查 Ngspice 是否可用

use super::{Tool, ToolContext, ToolOutput};
use anyhow::Result;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use std::process::Command;

pub struct NgspiceTool;

impl NgspiceTool {
    pub fn new() -> Self { Self }

    fn is_available() -> bool {
        Command::new("ngspice").arg("--version")
            .output().map(|o| o.status.success()).unwrap_or(false)
    }
}

#[derive(Deserialize)]
struct NgspiceInput {
    action: String,
    #[serde(default)]
    netlist: Option<String>,
    #[serde(default)]
    output_dir: Option<String>,
}

#[async_trait]
impl Tool for NgspiceTool {
    fn name(&self) -> &str { "ngspice" }
    fn description(&self) -> &str {
        "SPICE circuit simulation via Ngspice. Simulate analog circuits, \
         power supplies, signal integrity. Install: apt install ngspice. \
         Actions: simulate | check"
    }
    fn input_schema(&self) -> Value { json!({
        "type":"object","properties":{
            "action":{"type":"string","enum":["simulate","check"]},
            "netlist":{"type":"string","description":"SPICE netlist (.cir content)"},
            "output_dir":{"type":"string","description":"Output dir, default .carpai/spice/"}
        },"required":["action"]
    })}
    fn aliases(&self) -> &[&str] { &["spice", "circuit_sim", "analog_sim"] }

    async fn execute(&self, input: Value, _ctx: ToolContext) -> Result<ToolOutput> {
        let params: NgspiceInput = serde_json::from_value(input)?;

        let output = match params.action.as_str() {
            "check" => if Self::is_available() {
                "✅ Ngspice 已安装".into()
            } else {
                "❌ Ngspice 未安装: apt install ngspice / brew install ngspice".into()
            },
            "simulate" => match params.netlist {
                Some(ref netlist) => {
                    let out_dir = params.output_dir.as_deref().unwrap_or(".carpai/spice");
                    std::fs::create_dir_all(out_dir)?;

                    let cir = std::env::temp_dir().join(format!("carpai_spice_{}.cir", std::process::id()));
                    std::fs::write(&cir, netlist)?;

                    let result = Command::new("ngspice")
                        .args(["-b", "-r", &format!("{}/result.raw", out_dir)])
                        .arg(&cir)
                        .output();

                    let _ = std::fs::remove_file(&cir);

                    match result {
                        Ok(o) => {
                            let out = String::from_utf8_lossy(&o.stdout).to_string()
                                + &String::from_utf8_lossy(&o.stderr).to_string();
                            if o.status.success() {
                                // 提取关键信息: DC 工作点、AC 分析、瞬态分析摘要
                                let summary: Vec<&str> = out.lines()
                                    .filter(|l| l.contains("=") || l.contains(":") || l.contains("->"))
                                    .take(15).collect();
                                format!("✅ SPICE 仿真完成\n{}\n输出: {}/result.raw",
                                    summary.join("\n"), out_dir)
                            } else {
                                format!("❌ SPICE 仿真失败:\n{}", out)
                            }
                        }
                        Err(e) => format!("❌ Ngspice 执行失败: {}", e),
                    }
                }
                None => "❌ 缺少 netlist 参数".into(),
            },
            _ => "未知操作: simulate | check".into(),
        };

        Ok(ToolOutput { output, title: Some("Ngspice SPICE 仿真".into()), metadata: None, images: vec![] })
    }
}
