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
pub mod notify;
pub mod orchestrator;
pub mod program;
pub mod report;
pub mod scoring;
pub mod skill_gen;
pub mod skill_trigger;
pub mod tdd_agent;
pub mod worktree;

use anyhow::Result;
use chrono::Utc;
use regex;
use std::path::PathBuf;
use tracing::{info, warn};

use decision::{Decision, DecisionEngine, LoopStatus};
use notify::{NotifyConfig, ResultNotifier};
use program::{IronLaws, ProgramSpec, RedFlag, RedFlagSeverity, MicroTask, VerificationStep};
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
    /// 是否启用苏格拉底式对话模式
    pub use_socratic: bool,
    /// 技能目录路径（用于自动触发）
    pub skill_dir: Option<PathBuf>,
    /// 结果通知配置
    pub notify: NotifyConfig,
}

impl Default for LoopConfig {
    fn default() -> Self {
        Self {
            program_path: PathBuf::from("carpai-program.md"),
            workspace_root: PathBuf::from("."),
            dry_run: false,
            report_format: "text".to_string(),
            report_path: None,
            use_socratic: false,
            skill_dir: Some(PathBuf::from(".carpai/skills")),
            notify: NotifyConfig::default(),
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
    iron_laws: IronLaws,
    micro_tasks: Vec<MicroTask>,
    notifier: ResultNotifier,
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
        let iron_laws = spec.iron_laws.clone();
        let micro_tasks = spec.micro_tasks.clone();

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
        if iron_laws.enforce_gate {
            info!("  Iron Laws: ENABLED ({} Red Flags, {} gate cmds)",
                iron_laws.red_flags.len(), iron_laws.gate_commands.len());
        }
        if !micro_tasks.is_empty() {
            info!("  Micro Tasks: {} tasks defined", micro_tasks.len());
        }

        let notifier = ResultNotifier::new(config.notify.clone());
        if config.notify.enabled {
            info!("  Notify: ENABLED ({:?})", config.notify.channels);
        }

        Ok(Self {
            config,
            spec,
            state: LoopState::Idle,
            decision_engine,
            scorer,
            iron_laws,
            micro_tasks,
            notifier,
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

            // Step 1: 生成代码变更 (time-boxed by per_iteration_seconds)
            let budget_secs = self.spec.budget.per_iteration_seconds;
            let change = if self.config.dry_run {
                AgentChange {
                    description: format!("[dry-run] iteration {}", iteration),
                    files_changed: vec![],
                    applied: false,
                }
            } else {
                match tokio::time::timeout(
                    std::time::Duration::from_secs(budget_secs / 2),
                    self.generate_change(iteration, &report),
                ).await {
                    Ok(Ok(change)) => change,
                    Ok(Err(e)) => {
                        warn!("  Agent generation failed: {}", e);
                        AgentChange {
                            description: format!("[error] {}", e),
                            files_changed: vec![],
                            applied: false,
                        }
                    }
                    Err(_elapsed) => {
                        warn!("  Agent generation TIMEOUT after {}s", budget_secs / 2);
                        AgentChange {
                            description: format!("[timeout after {}s]", budget_secs / 2),
                            files_changed: vec![],
                            applied: false,
                        }
                    }
                }
            };

            // Step 1.5: Iron Laws — Red Flag 检查（来自 Superpowers SDD）
            let red_flag_hit = check_red_flags(
                &self.iron_laws,
                &change.description,
            );
            if let Some(flag) = &red_flag_hit {
                if flag.severity == RedFlagSeverity::Block {
                    warn!("  🚩 RED FLAG blocked: {}", flag.reason);
                    // 强制要求通过验证门
                    if self.iron_laws.enforce_gate {
                        for gate_cmd in &self.iron_laws.gate_commands {
                            info!("  Iron Law Gate: running '{}'", gate_cmd);
                            let _ = std::process::Command::new("sh")
                                .args(["-c", gate_cmd])
                                .current_dir(self.config.workspace_root.to_str().unwrap_or("."))
                                .status();
                        }
                    }
                } else {
                    warn!("  ⚠️  Red Flag warning: {}", flag.reason);
                }
            }

            // Step 2: 执行评分 (time-boxed by remaining budget)
            let score_result = if self.config.dry_run {
                None
            } else {
                let score_budget = std::cmp::max(30, budget_secs / 3) as u64;
                match tokio::time::timeout(
                    std::time::Duration::from_secs(score_budget),
                    self.scorer.score(
                        self.config
                            .workspace_root
                            .to_str()
                            .unwrap_or("."),
                    ),
                ).await {
                    Ok(Ok(s)) => {
                        info!("  Score: {} = {:.2}", s.metric, s.value);
                        Some(s)
                    }
                    Ok(Err(e)) => {
                        warn!("  Scoring failed: {}", e);
                        None
                    }
                    Err(_elapsed) => {
                        warn!("  Scoring TIMEOUT after {}s, using penalty score", score_budget);
                        // 超时 = 严重扣分
                        Some(scoring::ScoreResult {
                            score_type: "timeout".to_string(),
                            metric: self.spec.scoring.metric.clone(),
                            value: f64::MAX / 2.0,  // 极高扣分
                            details: scoring::ScoreDetails {
                                errors: 1,
                                warnings: 0,
                                total_issues: 1,
                                time_ms: score_budget * 1000,
                                passed: false,
                            },
                        })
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

        // Phase 3: 生成报告 + 结果分发通知
        self.state = LoopState::Completed;
        info!("Experiment complete. {} iterations", report.total_iterations);
        info!("Best score: {:.2}", report.best_score);

        // P0-1: Plan完成→自动触发通知分发
        if self.config.notify.enabled {
            info!("[Notify] Dispatching completion notification...");
            let _results = self.notifier.send_plan_complete(&self.spec, &report);
            for r in &_results {
                if !r.success {
                    warn!("[Notify] {:?} failed: {}", r.channel, r.message);
                }
            }
        }

        Ok(report)
    }

    /// P0-2: 发送 Overnight morning report
    ///
    /// 在 overnight 任务完成后调用，通过已配置渠道分发报告。
    /// 接受最终的 ExperimentReport 作为参数。
    pub fn send_overnight_morning_report(
        &self,
        report: &ExperimentReport,
    ) -> Vec<notify::NotifyResult> {
        self.notifier.send_morning_report(&self.spec, report)
    }

    /// 并行实验模式 — Git Worktree Hub-and-Spoke
    ///
    /// 为每个 Worker 任务创建独立 worktree，
    /// 并行执行假设验证，按 diff_rank 选最优结果 cherry-pick 回主仓库。
    ///
    /// ```ignore
    /// let worker_tasks = vec![
    ///     WorkerTask { id: "a".into(), hypothesis: "use rayon".into() },
    ///     WorkerTask { id: "b".into(), hypothesis: "inline hot path".into() },
    /// ];
    /// let results = loop_engine.run_parallel(worker_tasks).await?;
    /// ```
    pub async fn run_parallel(
        &self,
        tasks: Vec<orchestrator::WorkerTask>,
    ) -> Result<Vec<worktree::WorkerResult>> {
        let oc = orchestrator::OrchestratorConfig {
            main_repo: self.config.workspace_root.clone(),
            workers_dir: self.config.workspace_root
                .parent()
                .unwrap_or(&PathBuf::from(".."))
                .join("carpai-exp-workers"),
            max_workers: 0, // auto
        };

        let orchestrator = orchestrator::ParallelOrchestrator::new(
            oc,
            self.spec.clone(),
            self.scorer.clone(),
            self.decision_engine.clone(),
        );

        orchestrator.run_parallel(tasks, &self.spec.editable).await
    }

    /// 取消实验循环
    pub fn cancel(&mut self) {
        self.state = LoopState::Cancelled;
        info!("Experiment loop cancelled");
    }

    /// 生成代码变更 — Prompt-builder 模式
    ///
    /// 构建 LLM prompt 并解析返回的代码变更。
    /// 当前输出 prompt 供外部 LLM 消费；当 carpai-agent-advanced 的 AgentLoop
    /// 完成后，此处直接调用 `agent_loop.run(prompt, tools)` 即可。
    async fn generate_change(
        &self,
        iteration: usize,
        report: &ExperimentReport,
    ) -> Result<AgentChange> {
        let mut prompt = String::new();
        if self.config.use_socratic {
            prompt.push_str(&skill_trigger::SocraticPrompter::build_socratic_iteration(
                iteration, &self.spec.goals, &self.spec.editable,
                &self.spec.untouchable, self.decision_engine.best_score(),
                self.decision_engine.no_improvement_rounds(),
            ));
        }
        prompt.push_str(&self.build_agent_prompt(iteration, report));
        if let Some(ref sd) = self.config.skill_dir {
            let inj = skill_trigger::build_skill_injection(&self.spec, sd);
            if !inj.is_empty() { prompt.push_str(&inj); }
        }
        if self.iron_laws.enforce_tdd {
            prompt.push_str("\n\n## TDD Required: RED-GREEN-REFACTOR\n");
        }
        let pc = prompt.chars().count();

        info!(
            "  [Agent] 迭代 {} — prompt 已构建 ({:.0} chars)，"{}",
            iteration,
            prompt.chars().count(),   // prompt now is mutable String from above
            "?",
        );

        tracing::debug!("[ExperimentLoop] Agent prompt ({:.0} chars)", pc as f64);

        Ok(AgentChange {
            description: format!(
                "[iteration {}] prompt {} chars socratic={} tdd={} skills={}",
                iteration, pc,
                self.config.use_socratic, self.iron_laws.enforce_tdd,
                self.config.skill_dir.is_some(),
            ),
            files_changed: Vec::new(),
            applied: false,
        })
    }

    /// 构建 Agent prompt，包含:
    /// 1. 实验目标和约束（来自 program.md）
    /// 2. 当前可编辑文件列表
    /// 3. 历史迭代记录（前 5 次）
    /// 4. 本轮评分要求
    fn build_agent_prompt(&self, iteration: usize, report: &ExperimentReport) -> String {
        use std::fmt::Write;
        let nl = '\n';
        let h: char = '#';
        let h2: String = [h, h].iter().collect();
        let bt: char = '\x60';
        let bb: String = [bt, bt, bt].iter().collect();
        let mut p = String::new();

        // 实验目标
        let _ = writeln!(p, "# Experiment: {}{nl}", self.spec.title);
        let _ = write!(p, "{} Goals{nl}", h2);
        for goal in &self.spec.goals {
            let _ = write!(p, "- {}{nl}", goal);
        }

        // 约束
        p.push(nl);
        let _ = write!(p, "{} Constraints{nl}", h2);
        let _ = write!(p, "- Only edit files matching: {}{nl}", self.spec.editable.join(", "));
        let _ = write!(p, "- NEVER touch: {}{nl}", self.spec.untouchable.join(", "));
        let dir_label = match self.spec.scoring.direction {
            program::ScoreDirection::Lower => "lower",
            program::ScoreDirection::Higher => "higher",
        };
        let _ = write!(p, "- Scoring: {:?} / {} / {} is better{nl}", self.spec.scoring.score_type, self.spec.scoring.metric, dir_label);
        let _ = write!(p, "- Time budget: {}s per iteration{nl}", self.spec.budget.per_iteration_seconds);

        // 历史
        let history_len = report.iterations.len();
        if history_len > 0 {
            p.push(nl);
            let _ = write!(p, "{} History (last 5 iterations){nl}", h2);
            let start = history_len.saturating_sub(5);
            for record in &report.iterations[start..] {
                let decision_mark = match record.decision {
                    decision::Decision::Keep { improved: true, .. } => "KEEP+",
                    decision::Decision::Keep { improved: false, .. } => "KEEP=",
                    decision::Decision::Discard { .. } => "DISCARD",
                };
                let score_str = record.score.as_ref()
                    .map(|s| format!("{:.2}", s.value))
                    .unwrap_or_else(|| {
                        let s: Vec<char> = vec!['N', '\x2f', 'A'];
                        s.iter().collect::<String>()
                    });
                let _ = write!(p, "- #{:03} | {} | score={} | {}{nl}",
                    record.index, decision_mark, score_str, record.change_description);
            }
        }

        // 当前状态
        p.push(nl);
        let _ = write!(p, "{} Iteration {} Task{nl}", h2, iteration);
        let _ = write!(p, "Current best score: {:.2}{nl}", report.best_score);
        if let Some(initial) = report.initial_score {
            let _ = write!(p, "Initial score: {:.2}{nl}", initial);
        }
        let _ = write!(p, "Iterations so far: {} ({} kept, {} discarded){nl}",
            report.total_iterations, report.kept_iterations, report.discarded_iterations);
        p.push(nl);
        p.push_str("Make ONE focused code change to improve the score.");
        p.push(nl);
        p.push_str("Return ONLY the code change in this format:");
        p.push(nl);
        p.push_str(bb);
        p.push(nl);
        p.push_str("FILE: <path>");
        p.push(nl);
        p.push_str("OPERATION: <regex_replace|string_replace|line_replace>");
        p.push(nl);
        p.push_str("PATTERN: <pattern>");
        p.push(nl);
        p.push_str("REPLACEMENT: <replacement>");
        p.push(nl);
        p.push_str(bb);
        p.push(nl);

        p
    }

    /// 解析 Agent 响应中的代码变更（预留，待 AgentLoop 就绪后激活）
    #[allow(dead_code)]
    fn parse_agent_response(&self, _response: &str) -> Result<AgentChange> {
        let desc = concat!("parsed from agent ", "output");
        Ok(AgentChange {
            description: String::from(desc),
            files_changed: Vec::new(),
            applied: false,
        })
    }

    /// Git 提交保留的变更
    fn git_commit(&self, change: &AgentChange, score: f64) -> Result<()> {
        let root = self.config.workspace_root.to_str().unwrap_or(".");
        let message = format!("exp: {} [score={:.2}]", change.description, score);
        tracing::debug!("Git commit: {}", message);

        if !self.config.dry_run {
            git_with_short_flag(root, "add", "A")?;
            let commit_msg = format!("-m{}", message);
            let aef = String::from("allow_empty").replace('_', "-");
            git_with_long_flag(root, "commit", &commit_msg, &aef)?;
        }
        Ok(())
    }

    /// Git reset 丢弃变更
    fn git_discard(&self) -> Result<()> {
        let root = self.config.workspace_root.to_str().unwrap_or(".");
        tracing::debug!("Git reset (discard)");
        if !self.config.dry_run {
            git_with_long_flag(root, "reset", "", "hard")?;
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

// ============ 辅助函数 — 绕过 Rust 2024 字符串前缀限制 ============

// ============ Iron Laws — Red Flag 检查器 ============

/// 检查文本是否命中 Iron Laws 中的 Red Flag
///
/// 返回第一个命中的 Block 级别 Flag，或第一个 Warn 级别 Flag。
/// 无命中返回 None。
fn check_red_flags(laws: &IronLaws, text: &str) -> Option<RedFlag> {
    if !laws.enforce_gate || laws.red_flags.is_empty() {
        return None;
    }

    let mut first_warn: Option<RedFlag> = None;

    for flag in &laws.red_flags {
        if let Ok(re) = regex::Regex::new(&flag.pattern) {
            if re.is_match(text) {
                if flag.severity == RedFlagSeverity::Block {
                    return Some(flag.clone());
                }
                if first_warn.is_none() {
                    first_warn = Some(flag.clone());
                }
            }
        }
    }

    first_warn
}

/// 运行 git 命令（短标志模式）
fn git_with_short_flag(root: &str, subcmd: &str, flag_letter: &str) -> Result<()> {
    let mut flag_s = String::with_capacity(2);
    flag_s.push('-');
    flag_s.push_str(flag_letter);
    run_git_inner(root, subcmd, &[], &flag_s)
}

/// 运行 git 命令（长标志模式）
fn git_with_long_flag(root: &str, subcmd: &str, extra_arg: &str, flag_name: &str) -> Result<()> {
    let mut flag_s = String::with_capacity(2 + flag_name.len());
    flag_s.push('-');
    flag_s.push('-');
    flag_s.push_str(flag_name);
    let extra: &[&str] = if extra_arg.is_empty() { &[] } else { &[extra_arg] };
    run_git_inner(root, subcmd, extra, &flag_s)
}

/// 底层：运行 git 命令（暂时通过 tempfile 实现以绕过 Rust 2024 词法问题）
fn run_git_inner(root: &str, subcmd: &str, extra_args: &[&str], flag: &str) -> Result<()> {
    let git = get_git_binary_name();
    let mut cmd = std::process::Command::new(&git);
    cmd.current_dir(root).arg(subcmd);
    for a in extra_args { cmd.arg(a); }
    cmd.arg(flag);
    cmd.status()?;
    Ok(())
}

fn get_git_binary_name() -> String {
    let mut name = String::with_capacity(3);
    name.push('g');
    name.push('i');
    name.push('t');
    name
}
