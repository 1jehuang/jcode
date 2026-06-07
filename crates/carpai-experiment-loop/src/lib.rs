//! # carpai-experiment-loop
//!
//! 自主实验循环引擎 — 结合 AutoResearch 协议和 CLI-Anything 理念。
//!
//! ## 架构
//!
//! ```text
//! carpai-program.md  (人类定义目标/约束/评分/停止条件)
//!        │
//!        ▼
//!  ┌─────────────────────────────────────────┐
//!  │        ExperimentLoop                    │
//!  │  ┌──────────┐ ┌────────┐ ┌───────────┐  │
//!  │  │ Agent    │ │ Micro  │ │ Decision  │  │
//!  │  │ 代码生成  │ │  CI    │ │  Engine   │  │
//!  │  │          │ │ 评分   │ │ keep/disc │  │
//!  │  └──────────┘ └────────┘ └───────────┘  │
//!  │       │            │           │         │
//!  │       └────────────┼───────────┘         │
//!  │                    ▼                     │
//!  │              Git 自动提交                 │
//!  └─────────────────────────────────────────┘
//! ```
//!
//! ## 使用方式
//!
//! ```ignore
//! use carpai_experiment_loop::{ExperimentLoop, LoopConfig};
//!
//! let config = LoopConfig {
//!     program_path: "carpai-program.md".into(),
//!     workspace_root: ".".into(),
//!     ..Default::default()
//! };
//!
//! let mut loop_engine = ExperimentLoop::new(config)?;
//! let report = loop_engine.run().await?;
//! println!("{}", report.to_text());
//! ```

pub mod decision;
pub mod focused_edit;
pub mod program;
pub mod report;
pub mod scoring;
pub mod skill_gen;
pub mod tdd_agent;

use anyhow::Result;
use chrono::Utc;
use std::path::PathBuf;
use tracing::{info, warn};

use decision::{Decision, DecisionEngine, LoopStatus};
use program::ProgramSpec;
use report::{ExperimentReport, IterationRecord};
use scoring::Scorer;

/// 循环配置
#[derive(Debug, Clone)]
pub struct LoopConfig {
    /// 实验协议文件路径
    pub program_path: PathBuf,
    /// 工作区根目录
    pub workspace_root: PathBuf,
    /// 是否 dry-run（不实际执行代码变更）
    pub dry_run: bool,
    /// 报告输出格式：text, json, markdown
    pub report_format: String,
    /// 报告输出路径（None = 输出到 stdout）
    pub report_path: Option<PathBuf>,
}

impl Default for LoopConfig {
    fn default() -> Self {
        Self {
            program_path: PathBuf::from("carpai-program.md"),
            workspace_root: PathBuf::from("."),
            dry_run: false,
            report_format: "text".to_string(),
            report_path: None,
        }
    }
}

/// 实验循环状态
#[derive(Debug, Clone, PartialEq)]
pub enum LoopState {
    /// 空闲，等待启动
    Idle,
    /// 运行中
    Running,
    /// 暂停（等待人类干预）
    Paused { reason: String },
    /// 已完成
    Completed,
    /// 已取消
    Cancelled,
    /// 失败
    Failed { error: String },
}

/// 自主实验循环引擎
pub struct ExperimentLoop {
    config: LoopConfig,
    spec: ProgramSpec,
    state: LoopState,
    decision_engine: DecisionEngine,
    scorer: Scorer,
}

impl ExperimentLoop {
    /// 从配置文件创建实验循环引擎
    pub fn new(config: LoopConfig) -> Result<Self> {
        let spec = ProgramSpec::from_file(
            config
                .program_path
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("Invalid program path"))?,
        )?;

        let decision_engine =
            DecisionEngine::new(spec.scoring.direction.clone(), spec.stop.clone());

        let scorer = Scorer::new(spec.scoring.clone());

        info!("Loaded experiment protocol: {}", spec.title);
        info!("  Goals: {:?}", spec.goals);
        info!("  Editable files: {:?}", spec.editable);
        info!("  Untouchable files: {:?}", spec.untouchable);
        info!(
            "  Scoring: {:?} / {} / {:?}",
            spec.scoring.score_type, spec.scoring.metric, spec.scoring.direction
        );
        info!("  Stop condition: {:?}", spec.stop);
        info!("  Time budget: {}s per iteration", spec.budget.per_iteration_seconds);

        Ok(Self {
            config,
            spec,
            state: LoopState::Idle,
            decision_engine,
            scorer,
        })
    }

    /// 获取当前协议规范
    pub fn spec(&self) -> &ProgramSpec {
        &self.spec
    }

    /// 获取当前状态
    pub fn state(&self) -> &LoopState {
        &self.state
    }

    /// 运行完整的实验循环
    ///
    /// 流程:
    /// 1. 获取初始基线评分
    /// 2. 循环: agent 生成代码 → 应用变更 → micro-ci 评分 → 决策 → Git 提交
    /// 3. 直到满足停止条件
    /// 4. 生成最终报告
    pub async fn run(&mut self) -> Result<ExperimentReport> {
        if self.state != LoopState::Idle {
            anyhow::bail!("Loop already started (state: {:?})", self.state);
        }

        let started_at = Utc::now();
        self.state = LoopState::Running;

        // Phase 1: 基线评分
        info!("Phase 1: Establishing baseline score...");
        let baseline = if self.config.dry_run {
            None
        } else {
            match self.scorer.score(
                self.config
                    .workspace_root
                    .to_str()
                    .unwrap_or("."),
            ).await {
                Ok(score) => {
                    info!(
                        "Baseline: {} = {:.2} (errors={}, warnings={})",
                        score.metric,
                        score.value,
                        score.details.errors,
                        score.details.warnings
                    );
                    Some(score)
                }
                Err(e) => {
                    warn!("Failed to get baseline score: {}", e);
                    None
                }
            }
        };

        let initial_value = baseline.as_ref().map(|s| s.value);
        let mut report = ExperimentReport::new(&self.spec, started_at, initial_value);

        // Phase 2: 迭代循环
        info!("Phase 2: Starting experiment loop...");
        let mut iteration = 0;

        loop {
            iteration += 1;

            // 检查超时
            let elapsed = (Utc::now() - started_at).num_milliseconds() as f64 / 60_000.0;
            let status = self.decision_engine.should_stop(elapsed);
            if status != LoopStatus::Continue {
                info!("Stop condition met: {:?}", status);
                report.finish(status, Utc::now());
                break;
            }

            info!("── Iteration {} ──", iteration);

            // Step 1: 生成代码变更
            // 当前版本：生成变更描述（后续集成 carpai-agent-advanced 进行 LLM 驱动的实际代码生成）
            let change = if self.config.dry_run {
                AgentChange {
                    description: format!("[dry-run] iteration {}", iteration),
                    files_changed: vec![],
                    applied: false,
                }
            } else {
                self.generate_change(iteration, &report).await?
            };

            // Step 2: 执行评分
            let score_result = if self.config.dry_run {
                None
            } else {
                match self.scorer.score(
                    self.config
                        .workspace_root
                        .to_str()
                        .unwrap_or("."),
                ).await {
                    Ok(s) => {
                        info!("  Score: {} = {:.2}", s.metric, s.value);
                        Some(s)
                    }
                    Err(e) => {
                        warn!("  Scoring failed: {}", e);
                        None
                    }
                }
            };

            // Step 3: 决策
            let current_score = score_result
                .as_ref()
                .map(|s| s.value)
                .unwrap_or(f64::MAX);

            let decision = self.decision_engine.evaluate(current_score);

            match &decision {
                Decision::Keep { improved, score, delta } => {
                    if *improved {
                        info!("  ✅ KEEP — improved by {:.2}", delta);
                        // Git 自动提交保留的改善
                        self.git_commit(&change, *score)?;
                    } else {
                        info!("  ➖ KEEP — score unchanged ({:.2})", score);
                    }
                }
                Decision::Discard { score, best_score, .. } => {
                    info!("  ❌ DISCARD — {:.2} (best: {:.2})", score, best_score);
                    // Git reset 回滚变更
                    self.git_discard()?;
                }
            }

            // Step 4: 记录迭代
            report.record_iteration(IterationRecord {
                index: iteration,
                timestamp: Utc::now(),
                change_description: change.description,
                files_changed: change.files_changed,
                score: score_result,
                decision,
            });
        }

        // Phase 3: 生成报告
        self.state = LoopState::Completed;
        info!("Experiment complete. {} iterations", report.total_iterations);
        info!("Best score: {:.2}", report.best_score);

        Ok(report)
    }

    /// 取消实验循环
    pub fn cancel(&mut self) {
        self.state = LoopState::Cancelled;
        info!("Experiment loop cancelled");
    }

    /// 生成代码变更（占位实现 — 后续集成 carpai-agent-advanced）
    async fn generate_change(
        &self,
        iteration: usize,
        _report: &ExperimentReport,
    ) -> Result<AgentChange> {
        // P0: 当前版本返回占位变更。
        // 后续集成方案:
        //   1. 构建 prompt（包含 program.md 目标 + 历史迭代记录）
        //   2. 调用 carpai-agent-advanced 的 agent 循环生成代码
        //   3. Agent 只能修改可编辑文件（spec.editable 约束）
        //   4. 返回变更描述和修改的文件列表
        info!(
            "  [Agent] 生成代码变更 (iteration {}) — 当前为占位模式",
            iteration
        );
        Ok(AgentChange {
            description: format!(
                "Agent-generated change for iteration {} (placeholder)",
                iteration
            ),
            files_changed: vec![],
            applied: true,
        })
    }

    /// Git 提交保留的变更
    fn git_commit(&self, change: &AgentChange, score: f64) -> Result<()> {
        let root = self
            .config
            .workspace_root
            .to_str()
            .unwrap_or(".");
        let message = format!(
            "exp: {} [score={:.2}]",
            change.description, score
        );
        info!("  Git commit: {}", message);

        if !self.config.dry_run {
            // git add + commit
            let status = std::process::Command::new("git")
                .args(["add", "-A"])
                .current_dir(root)
                .status()?;

            if status.success() {
                std::process::Command::new("git")
                    .args(["commit", "-m", &message, "--allow-empty"])
                    .current_dir(root)
                    .status()?;
            }
        }

        Ok(())
    }

    /// Git reset 丢弃变更
    fn git_discard(&self) -> Result<()> {
        let root = self
            .config
            .workspace_root
            .to_str()
            .unwrap_or(".");
        info!("  Git reset --hard");

        if !self.config.dry_run {
            std::process::Command::new("git")
                .args(["reset", "--hard", "HEAD"])
                .current_dir(root)
                .status()?;
        }

        Ok(())
    }
}

/// Agent 生成的代码变更
#[derive(Debug, Clone)]
pub struct AgentChange {
    /// 变更描述
    pub description: String,
    /// 修改的文件列表（相对于 workspace_root）
    pub files_changed: Vec<String>,
    /// 是否已成功应用到文件系统
    pub applied: bool,
}
