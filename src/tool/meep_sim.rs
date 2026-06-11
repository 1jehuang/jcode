//! Meep FDTD 电磁场仿真工具
//! Category: Hardware/EDA
//!
//! 集成 MIT 开源电磁场仿真引擎 Meep (NanoComp/meep)
//! Python 子进程调用，用完释放，零常驻内存
//!
//! 子命令:
//!   simulate — 运行电磁场仿真
//!   check    — 检查 Meep 是否可用

use super::{Tool, ToolContext, ToolOutput};
use anyhow::Result;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use std::process::Command;

pub struct MeepSimTool;

impl MeepSimTool {
    pub fn new() -> Self { Self }

    fn is_available() -> bool {
        Command::new("python3")
            .args(["-c", "import meep; print(meep.__version__)"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    fn run_meep_script(script: &str, out_dir: &str) -> Result<String> {
        let tmp = std::env::temp_dir().join(format!("carpai_meep_{}.py", std::process::id()));
        let script_with_h5 = format!(
            "import meep as mp\nimport h5py, os, sys\nos.chdir('{}')\n{}",
            out_dir, script
        );
        std::fs::write(&tmp, &script_with_h5)?;

        let output = Command::new("python3")
            .arg(&tmp)
            .output()?;
        let _ = std::fs::remove_file(&tmp);

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !output.status.success() {
            return Err(anyhow::anyhow!("Meep 仿真失败: {}", stderr));
        }
        Ok(format!("{}\n{}", stdout.trim(), stderr.trim()).trim().to_string())
    }
}

#[derive(Deserialize)]
struct MeepInput {
    action: String,
    #[serde(default)]
    script: Option<String>,
    #[serde(default)]
    output_dir: Option<String>,
}

#[async_trait]
impl Tool for MeepSimTool {
    fn name(&self) -> &str { "meep_sim" }
    fn description(&self) -> &str {
        "FDTD electromagnetic simulation via MIT Meep. Run antenna/RF/optical \
         simulations. Meep must be installed (pip install meep). \
         Actions: simulate | check"
    }
    fn input_schema(&self) -> Value { json!({
        "type":"object","properties":{
            "action":{"type":"string","enum":["simulate","check"]},
            "script":{"type":"string","description":"Meep Python script"},
            "output_dir":{"type":"string","description":"HDF5 output dir, default .carpai/sim/"}
        },"required":["action"]
    })}
    fn aliases(&self) -> &[&str] { &["meep", "fdtd", "em_sim"] }

    async fn execute(&self, input: Value, _ctx: ToolContext) -> Result<ToolOutput> {
        let params: MeepInput = serde_json::from_value(input)?;
        let out_dir = params.output_dir.as_deref().unwrap_or(".carpai/sim");
        std::fs::create_dir_all(out_dir)?;

        let output = match params.action.as_str() {
            "check" => if Self::is_available() {
                "✅ Meep 已安装".into()
            } else {
                "❌ Meep 未安装: pip install meep".into()
            },
            "simulate" => match params.script {
                Some(ref s) => match Self::run_meep_script(s, out_dir) {
                    Ok(r) => format!("✅ 仿真完成\n{}", r),
                    Err(e) => format!("❌ {}", e),
                },
                None => "❌ 缺少 script 参数".into(),
            },
            _ => "未知操作".into(),
        };

        Ok(ToolOutput { output, title: Some("Meep 电磁场仿真".into()), metadata: None, images: vec![] })
    }
}
