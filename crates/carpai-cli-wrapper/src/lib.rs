//! # carpai-cli-wrapper
//!
//! 源码→CLI 包装器流水线 — 基于 CLI-Anything 的 7 阶段自动化方法。
//!
//! ## 架构
//!
//! ```text
//! 输入: 任意代码库 (本地路径 或 GitHub URL)
//!        │
//!        ▼
//! ┌──────────────────────────────────────────────┐
//! │  7-Phase Pipeline                             │
//! │  Phase 1: 分析 (Analyze)      → 代码库结构    │
//! │  Phase 2: 设计 (Design)       → CLI 架构      │
//! │  Phase 3: 实现 (Implement)    → 代码生成      │
//! │  Phase 4: 测试计划 (PlanTest)  → TEST.md     │
//! │  Phase 5: 编写测试 (WriteTest) → 测试套件     │
//! │  Phase 6: 文档 (Document)     → README + SKILL │
//! │  Phase 7: 发布 (Release)      → 可安装包      │
//! └──────────────────────────────────────────────┘
//!        │
//!        ▼
//! 输出: 可安装的 CLI 工具 + TEST.md + SKILL.md + README.md
//! ```
//!
//! ## 使用方式
//!
//! ```ignore
//! use carpai_cli_wrapper::{CliWrapperPipeline, PipelineConfig};
//!
//! let config = PipelineConfig {
//!     target_path: "./my-project".into(),
//!     output_dir: "./generated-cli".into(),
//!     ..Default::default()
//! };
//!
//! let mut pipeline = CliWrapperPipeline::new(config);
//! let result = pipeline.run().await?;
//! println!("Generated CLI at: {}", result.output_dir.display());
//! ```

pub mod analyze;
pub mod design;
pub mod implement;
pub mod test_plan;
pub mod test_write;
pub mod document;
pub mod release;

use anyhow::Result;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tracing::info;

// ============ 核心类型 ============

/// 流水线配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineConfig {
    /// 目标代码库路径
    pub target_path: PathBuf,
    /// 生成输出目录
    pub output_dir: PathBuf,
    /// CLI 名称（默认从目标项目推断）
    pub cli_name: Option<String>,
    /// 目标编程语言（默认自动检测）
    pub language: Option<String>,
    /// 是否 dry-run（不实际写入文件）
    pub dry_run: bool,
    /// 跳过哪些阶段（0-based index）
    #[serde(default)]
    pub skip_phases: Vec<usize>,
}

impl Default for PipelineConfig {
    fn default() -> Self {
        Self {
            target_path: PathBuf::from("."),
            output_dir: PathBuf::from("./generated-cli"),
            cli_name: None,
            language: None,
            dry_run: false,
            skip_phases: Vec::new(),
        }
    }
}

/// 流水线运行结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipelineResult {
    /// 输出目录
    pub output_dir: PathBuf,
    /// 生成的 CLI 入口文件路径
    pub cli_entry: Option<PathBuf>,
    /// 生成的 TEST.md 路径
    pub test_md_path: Option<PathBuf>,
    /// 生成的 SKILL.md 路径
    pub skill_md_path: Option<PathBuf>,
    /// 生成的 README.md 路径
    pub readme_path: Option<PathBuf>,
    /// 总耗时
    pub elapsed_seconds: f64,
    /// 各阶段完成状态
    pub phases_completed: Vec<bool>,
    /// 是否成功（所有阶段通过）
    pub success: bool,
    /// 错误信息
    #[serde(default)]
    pub errors: Vec<String>,
    /// 警告信息
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// 阶段状态
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum PhaseStatus {
    Pending,
    Running,
    Completed,
    Skipped,
    Failed { reason: String },
}

/// 代码库分析结果 (Phase 1)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalysisResult {
    /// 项目名称
    pub project_name: String,
    /// 编程语言
    pub language: String,
    /// 入口点（main 函数位置）
    pub entry_points: Vec<String>,
    /// 公共 API（公共函数/类型）
    pub public_apis: Vec<ApiDescriptor>,
    /// 命令分组建议
    pub command_groups: Vec<String>,
    /// 配置文件位置
    pub config_files: Vec<String>,
    /// 数据模型（struct/class）
    pub data_models: Vec<String>,
}

/// API 描述符
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiDescriptor {
    /// 名称
    pub name: String,
    /// 类型: function, struct, trait, class, method
    pub kind: String,
    /// 文件位置
    pub location: String,
    /// 参数列表
    pub params: Vec<String>,
    /// 返回值类型
    pub return_type: Option<String>,
    /// 文档注释
    pub doc: Option<String>,
}

/// CLI 架构设计 (Phase 2)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CliArchitecture {
    /// CLI 名称
    pub name: String,
    /// 命令树
    pub command_tree: CommandTreeNode,
    /// 输出格式: json, text, yaml
    pub output_formats: Vec<String>,
    /// 持久化状态模型
    pub state_model: StateModel,
    /// REPL 配置
    pub repl_config: ReplConfig,
}

/// 命令树节点
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandTreeNode {
    /// 命令名称
    pub name: String,
    /// 描述
    pub description: String,
    /// 子命令
    #[serde(default)]
    pub subcommands: Vec<CommandTreeNode>,
    /// 参数
    #[serde(default)]
    pub params: Vec<CommandParam>,
    /// 对应的原始 API
    pub api_binding: Option<String>,
}

/// 命令参数
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandParam {
    pub name: String,
    pub param_type: String,
    pub required: bool,
    pub description: Option<String>,
    pub default: Option<String>,
}

/// 状态模型
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StateModel {
    /// 状态存储方式: json_file, sqlite, memory
    pub storage: String,
    /// 支持 undo/redo
    pub supports_undo: bool,
    /// 会话级状态字段
    pub session_fields: Vec<String>,
}

/// REPL 配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplConfig {
    /// 是否启用 REPL 模式
    pub enabled: bool,
    /// REPL 提示符
    pub prompt: String,
    /// 历史记录路径
    pub history_path: Option<String>,
}

// ============ 流水线引擎 ============

/// CLI 包装器流水线
pub struct CliWrapperPipeline {
    config: PipelineConfig,
    analysis: Option<AnalysisResult>,
    architecture: Option<CliArchitecture>,
}

impl CliWrapperPipeline {
    pub fn new(config: PipelineConfig) -> Self {
        Self {
            config,
            analysis: None,
            architecture: None,
        }
    }

    /// 运行完整 7 阶段流水线
    pub async fn run(&mut self) -> Result<PipelineResult> {
        let start = Utc::now();
        let mut result = PipelineResult {
            output_dir: self.config.output_dir.clone(),
            cli_entry: None,
            test_md_path: None,
            skill_md_path: None,
            readme_path: None,
            elapsed_seconds: 0.0,
            phases_completed: vec![false; 7],
            success: true,
            errors: Vec::new(),
            warnings: Vec::new(),
        };

        info!("=== CLI Wrapper Pipeline: {} ===", self.target_name());

        // Phase 1: 分析
        if !self.skip_phase(0) {
            info!("Phase 1/7: Analyzing codebase...");
            match analyze::analyze_codebase(&self.config) {
                Ok(analysis) => {
                    self.analysis = Some(analysis);
                    result.phases_completed[0] = true;
                    info!("  ✅ Analysis complete");
                }
                Err(e) => {
                    result.errors.push(format!("Phase 1 failed: {}", e));
                    result.success = false;
                    return Ok(result);
                }
            }
        } else {
            result.phases_completed[0] = true;
        }

        // Phase 2: 设计
        if !self.skip_phase(1) {
            info!("Phase 2/7: Designing CLI architecture...");
            let analysis = self.analysis.as_ref().unwrap();
            match design::design_cli_architecture(&self.config, analysis) {
                Ok(arch) => {
                    let cmd_count = count_commands(&arch.command_tree);
                    self.architecture = Some(arch);
                    result.phases_completed[1] = true;
                    info!("  ✅ Architecture designed: {} commands", cmd_count);
                }
                Err(e) => {
                    result.errors.push(format!("Phase 2 failed: {}", e));
                    result.success = false;
                    return Ok(result);
                }
            }
        } else {
            result.phases_completed[1] = true;
        }

        // Phase 3: 实现 CLI 代码
        if !self.skip_phase(2) {
            info!("Phase 3/7: Implementing CLI code...");
            let arch = self.architecture.as_ref().unwrap();
            match implement::generate_cli_code(&self.config, arch) {
                Ok(entry_path) => {
                    result.cli_entry = Some(entry_path);
                    result.phases_completed[2] = true;
                    info!("  ✅ CLI code generated");
                }
                Err(e) => {
                    result.errors.push(format!("Phase 3 failed: {}", e));
                    result.success = false;
                    return Ok(result);
                }
            }
        } else {
            result.phases_completed[2] = true;
        }

        // Phase 4: 测试计划
        if !self.skip_phase(3) {
            info!("Phase 4/7: Planning tests...");
            let arch = self.architecture.as_ref().unwrap();
            match test_plan::plan_tests(&self.config, arch) {
                Ok(path) => {
                    result.test_md_path = Some(path);
                    result.phases_completed[3] = true;
                    info!("  ✅ Test plan written");
                }
                Err(e) => {
                    result.warnings.push(format!("Phase 4 warning: {}", e));
                    result.phases_completed[3] = true;
                }
            }
        } else {
            result.phases_completed[3] = true;
        }

        // Phase 5: 编写测试
        if !self.skip_phase(4) {
            info!("Phase 5/7: Writing tests...");
            match test_write::generate_tests(&self.config) {
                Ok(_) => {
                    result.phases_completed[4] = true;
                    info!("  ✅ Tests written");
                }
                Err(e) => {
                    result.warnings.push(format!("Phase 5 warning: {}", e));
                    result.phases_completed[4] = true;
                }
            }
        } else {
            result.phases_completed[4] = true;
        }

        // Phase 6: 文档
        if !self.skip_phase(5) {
            info!("Phase 6/7: Generating documentation + SKILL.md...");
            match document::generate_docs(&self.config) {
                Ok(doc_paths) => {
                    result.readme_path = doc_paths.readme;
                    result.skill_md_path = doc_paths.skill_md;
                    result.phases_completed[5] = true;
                    info!("  ✅ Documentation generated");
                }
                Err(e) => {
                    result.warnings.push(format!("Phase 6 warning: {}", e));
                    result.phases_completed[5] = true;
                }
            }
        } else {
            result.phases_completed[5] = true;
        }

        // Phase 7: 发布
        if !self.skip_phase(6) {
            info!("Phase 7/7: Packaging for release...");
            match release::package_cli(&self.config) {
                Ok(_) => {
                    result.phases_completed[6] = true;
                    info!("  ✅ Release package ready");
                }
                Err(e) => {
                    result.warnings.push(format!("Phase 7 warning: {}", e));
                    result.phases_completed[6] = true;
                }
            }
        } else {
            result.phases_completed[6] = true;
        }

        result.elapsed_seconds = (Utc::now() - start).num_milliseconds() as f64 / 1000.0;
        result.success = result.errors.is_empty();

        info!(
            "=== Pipeline complete in {:.1}s ===",
            result.elapsed_seconds
        );
        Ok(result)
    }

    fn skip_phase(&self, index: usize) -> bool {
        self.config.skip_phases.contains(&index)
    }

    fn target_name(&self) -> String {
        self.config
            .cli_name
            .clone()
            .unwrap_or_else(|| {
                self.config
                    .target_path
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "unknown".to_string())
            })
    }
}

fn count_commands(node: &CommandTreeNode) -> usize {
    1 + node.subcommands.iter().map(|c| count_commands(c)).sum::<usize>()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pipeline_config_default() {
        let config = PipelineConfig::default();
        assert_eq!(config.target_path, PathBuf::from("."));
        assert_eq!(config.output_dir, PathBuf::from("./generated-cli"));
        assert!(!config.dry_run);
    }
}
