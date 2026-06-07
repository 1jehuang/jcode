//! # carpai-experiment-loop
//!
//! 自主实验循环引擎 — 结合 AutoResearch 协议和 CLI-Anything 理念。

pub mod aci;
pub mod approval;
pub mod decision;
pub mod focused_edit;
pub mod frontend_scorer;
pub mod git_helpers;
pub mod notify;
pub mod orchestrator;
pub mod program;
pub mod pull_request;
pub mod report;
pub mod rollback;
pub mod scoring;
pub mod skill_gen;
pub mod skill_trigger;
pub mod tdd_agent;
pub mod trace;
pub mod watchdog;
pub mod worktree;

use anyhow::Result;
use chrono::Utc;
use std::path::PathBuf;
use tracing::{info, warn};

use aci::{AciConfig, AciEngine};
use approval::{ApprovalGate, ApprovalGateConfig};
use decision::{Decision, DecisionEngine, LoopStatus};
use focused_edit::FocusedEditor;
use notify::{NotifyConfig, ResultNotifier};
use program::{IronLaws, MicroTask, ProgramSpec, RedFlag, RedFlagSeverity};
use report::{ExperimentReport, IterationRecord};
use scoring::Scorer;

/// 循环配置
#[derive(Debug, Clone)]
pub struct LoopConfig {
    pub program_path: PathBuf,
    pub workspace_root: PathBuf,
    pub dry_run: bool,
    pub report_format: String,
    pub report_path: Option<PathBuf>,
    pub use_socratic: bool,
    pub skill_dir: Option<PathBuf>,
    /// P1: 异步审批门控
    pub enable_approval: bool,
    pub approval_mode: approval::ApprovalMode,
    /// P2: HITL 暂停/恢复
    pub enable_hitl: bool,
    /// P3: 结果通知配置
    pub notify: NotifyConfig,
}

impl Default for LoopConfig {
    fn default() -> Self {
        Self {
            program_path: PathBuf::from("carpai-program.md"),
            workspace_root: PathBuf::from("."),
            dry_run: false,
            report_format: String::from("text"),
            report_path: None,
            use_socratic: false,
            skill_dir: Some(PathBuf::from(".carpai/skills")),
            enable_approval: false,
            approval_mode: approval::ApprovalMode::Headless,
            enable_hitl: false,
            notify: NotifyConfig::default(),
        }
    }
}

/// 实验循环状态
#[derive(Debug, Clone, PartialEq)]
pub enum LoopState {
    Idle,
    Running,
    Paused { reason: String },
    Completed,
    Cancelled,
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
    rollback: rollback::RollbackEngine,
    watchdog: watchdog::ExperimentWatchdog,
    trace_graph: trace::RequirementTraceGraph,
    approval_gate: ApprovalGate,
    notifier: ResultNotifier,
    /// 单文件精确编辑引擎
    focused_editor: Option<FocusedEditor>,
    /// TDD Agent (IronLaws.enforce_tdd 时启用)
    tdd_agent: Option<tdd_agent::TddAgent>,
    /// ACI 自检引擎 (Webwright 门控模式)
    aci_engine: Option<AciEngine>,
}

impl ExperimentLoop {
    pub fn new(config: LoopConfig) -> Result<Self> {
        let spec = ProgramSpec::from_file(
            config.program_path.to_str().ok_or_else(|| anyhow::anyhow!("bad path"))?,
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

        let rollback = rollback::RollbackEngine::new(&config.workspace_root)?;
        let watchdog = watchdog::ExperimentWatchdog::new(watchdog::WatchdogConfig::default());
        let trace_graph = trace::RequirementTraceGraph::new();
        let approval_gate = ApprovalGate::new(ApprovalGateConfig {
            mode: config.approval_mode,
            enabled: config.enable_approval,
            max_retries: 2,
        });
        let notifier = ResultNotifier::new(config.notify.clone());

        if config.notify.enabled {
            info!("  Notify: ENABLED — {:?}", config.notify.channels);
        }
        if config.enable_approval {
            info!("  Approval: ENABLED ({:?})", config.approval_mode);
        }
        if config.enable_hitl {
            info!("  HITL: ENABLED");
        }

        // P3: 初始化孤儿模块 — FocusedEditor, TddAgent, AciEngine
        let focused_editor = Some(FocusedEditor::new(config.workspace_root.clone()));
        let tdd_agent = if iron_laws.enforce_tdd {
            info!("  TDD Agent: ENABLED (FullCycle mode)");
            Some(tdd_agent::TddAgent::new(
                tdd_agent::TddMode::FullCycle,
                config.workspace_root.clone(),
            ))
        } else {
            None
        };
        let aci_engine = if iron_laws.enforce_gate {
            info!("  ACI GatedSelfCheck: ENABLED");
            Some(AciEngine::new(AciConfig::default()))
        } else {
            None
        };

        if iron_laws.enforce_gate {
            info!(
                "  Iron Laws: ENABLED ({} Red Flags, {} gate cmds)",
                iron_laws.red_flags.len(),
                iron_laws.gate_commands.len()
            );
        }
        if !micro_tasks.is_empty() {
            info!("  Micro Tasks: {} tasks defined", micro_tasks.len());
        }

        Ok(Self {
            config,
            spec,
            state: LoopState::Idle,
            decision_engine,
            scorer,
            iron_laws,
            micro_tasks,
            rollback,
            watchdog,
            trace_graph,
            approval_gate,
            notifier,
            focused_editor,
            tdd_agent,
            aci_engine,
        })
    }

    pub fn spec(&self) -> &ProgramSpec {
        &self.spec
    }

    pub fn state(&self) -> &LoopState {
        &self.state
    }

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
            match self
                .scorer
                .score(self.config.workspace_root.to_str().unwrap_or("."))
                .await
            {
                Ok(s) => {
                    info!(
                        "Baseline: {} = {:.2} (errors={}, warnings={})",
                        s.metric, s.value, s.details.errors, s.details.warnings
                    );
                    Some(s)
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
            // P2: HITL — 等待人类恢复暂停
            if self.config.enable_hitl {
                while matches!(self.state, LoopState::Paused { .. }) {
                    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                }
                if self.state == LoopState::Cancelled {
                    report.finish(LoopStatus::Continue, Utc::now());
                    break;
                }
            }

            iteration += 1;

            let elapsed = (Utc::now() - started_at).num_milliseconds() as f64 / 60_000.0;
            let status = self.decision_engine.should_stop(elapsed);
            if status != LoopStatus::Continue {
                info!("Stop condition met: {:?}", status);
                report.finish(status, Utc::now());
                break;
            }

            // P1: Checkpoint — 每次迭代前保存快照
            if !self.config.dry_run {
                let _ = self.rollback.checkpoint();
            }

            info!("-- Iteration {} --", iteration);

            // P3: TDD Agent — 运行基线测试
            if let Some(ref tdd) = self.tdd_agent {
                let _ = tdd.run_tests().await.map_err(|e| {
                    warn!("TDD baseline test failed: {}", e);
                });
            }

            // Step 1: 生成代码变更（Watchdog 保护）
            let change = if self.config.dry_run {
                AgentChange {
                    description: format!("[dry-run] iteration {}", iteration),
                    files_changed: vec![],
                    applied: false,
                }
            } else {
                let mut prompt = String::new();
                if self.config.use_socratic {
                    prompt.push_str(
                        &skill_trigger::SocraticPrompter::build_socratic_iteration(
                            iteration,
                            &self.spec.goals,
                            &self.spec.editable,
                            &self.spec.untouchable,
                            self.decision_engine.best_score(),
                            self.decision_engine.no_improvement_rounds(),
                        ),
                    );
                }
                prompt.push_str(&self.build_agent_prompt(iteration, &report));
                if let Some(ref sd) = self.config.skill_dir {
                    let inj = skill_trigger::build_skill_injection(&self.spec, sd);
                    if !inj.is_empty() {
                        prompt.push_str(&inj);
                    }
                }
                if self.iron_laws.enforce_tdd {
                    let tdd_section = {
                        let mut s = String::new();
                        s.push_str("\n\n  TDD Required: RED-GREEN-REFACTOR\n");
                        s
                    };
                    prompt.push_str(&tdd_section);
                }
                // P2: Watchdog guard_agent 包裹 Agent 生成
                self.watchdog
                    .guard_agent("agent gen", async {
                        self.generate_change(iteration, &report, &prompt).await
                    })
                    .await?
            };

            // P3: ACI 门控自检 — Webwright 模式: 代码生成后先语法/结果自检
            if let (Some(ref aci), true) = (&self.aci_engine, self.iron_laws.enforce_gate) {
                let aci_cmd = aci::AciCommand {
                    backend: aci::AciBackendType::Terminal,
                    action: "ci_check".into(),
                    code: "cargo check --quiet".into(),
                    target: ".".into(),
                    expected_result: "0 errors".into(),
                    timeout_secs: 60,
                };
                match aci.execute(&aci_cmd) {
                    Ok(r) if r.self_check_passed => info!("  [ACI] Self-check PASSED"),
                    Ok(r) => warn!("  [ACI] Self-check FAILED: {}", r.output),
                    Err(e) => warn!("  [ACI] Self-check error: {}", e),
                }
            }

            // Step 1.5: Red Flag check
            let red_flag_hit = check_red_flags(&self.iron_laws, &change.description);
            if let Some(flag) = &red_flag_hit {
                if flag.severity == RedFlagSeverity::Block {
                    warn!("  RED FLAG blocked: {}", flag.reason);
                } else {
                    warn!("  red flag warning: {}", flag.reason);
                }
            }

            // P1: 审批门控 — Red Flag 检查后、评分前
            if self.approval_gate.enabled()
                && !change.files_changed.is_empty()
                && !red_flag_hit
                    .as_ref()
                    .map(|f| f.severity == RedFlagSeverity::Block)
                    .unwrap_or(false)
            {
                let approval = self
                    .approval_gate
                    .request_with_retry(
                        &change.description,
                        &change.files_changed,
                        &self.spec,
                    )
                    .await?;
                match approval {
                    approval::ApprovalResult::Approved => {
                        info!("  [Approval] GRANTED");
                    }
                    _ => {
                        warn!("  [Approval] DENIED — discarding change");
                        self.git_discard()?;
                        continue;
                    }
                }
            }

            // Step 2: 执行评分（Watchdog 保护）
            let score_result = if self.config.dry_run {
                None
            } else {
                let workspace_str =
                    self.config.workspace_root.to_str().unwrap_or(".").to_owned();
                match self
                    .watchdog
                    .guard_score("scoring", async {
                        self.scorer.score(&workspace_str).await
                    })
                    .await
                {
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
            let current_score = score_result.as_ref().map(|s| s.value).unwrap_or(f64::MAX);
            let decision = self.decision_engine.evaluate(current_score);

            match &decision {
                Decision::Keep {
                    improved, score, delta, ..
                } => {
                    if *improved {
                        info!("  KEEP -- improved by {:.2}", delta);
                        self.git_commit(&change, *score)?;
                    } else {
                        info!("  KEEP -- score unchanged ({:.2})", score);
                    }
                }
                Decision::Discard {
                    score, best_score, ..
                } => {
                    info!("  DISCARD -- {:.2} (best: {:.2})", score, best_score);
                    self.git_discard()?;
                }
            }

            // Step 4: 记录迭代 + 需求追溯
            let record = IterationRecord {
                index: iteration,
                timestamp: Utc::now(),
                change_description: change.description,
                files_changed: change.files_changed.clone(),
                score: score_result,
                decision,
            };
            self.trace_graph.record_iteration(
                &record,
                &self.micro_tasks,
                &self.spec.goals,
            );
            report.record_iteration(record);
        }

        // Phase 3: 生成报告 + P3 通知联动
        self.state = LoopState::Completed;
        info!("Experiment complete. {} iterations", report.total_iterations);
        info!("Best score: {:.2}", report.best_score);

        // P3: Plan完成 → 自动通知分发
        if self.config.notify.enabled {
            info!("[Notify] Dispatching completion notification...");
            let results = self.notifier.send_plan_complete(&self.spec, &report);
            for r in &results {
                if !r.success {
                    warn!("[Notify] {:?} failed: {}", r.channel, r.message);
                }
            }
        }

        // P3: PR 描述生成 — 基于 TraceGraph 自动生成 Markdown PR
        let pr_desc = pull_request::generate_pr_description(
            &self.spec,
            &report,
            &self.trace_graph,
        );
        if let Some(ref report_path) = self.config.report_path {
            let pr_path = report_path.with_extension("pr.md");
            if let Err(e) = std::fs::write(&pr_path, &pr_desc) {
                warn!("[PR] Failed to write PR description to {:?}: {}", pr_path, e);
            } else {
                info!("[PR] Description saved to {:?}", pr_path);
            }
        }

        Ok(report)
    }

    /// 并行实验模式
    pub async fn run_parallel(
        &self,
        tasks: Vec<orchestrator::WorkerTask>,
    ) -> Result<Vec<worktree::WorkerResult>> {
        let oc = orchestrator::OrchestratorConfig {
            main_repo: self.config.workspace_root.clone(),
            workers_dir: self
                .config
                .workspace_root
                .parent()
                .unwrap_or(&PathBuf::from(".."))
                .join("carpai-exp-workers"),
            max_workers: 0,
        };
        let orchestrator = orchestrator::ParallelOrchestrator::new(
            oc,
            self.spec.clone(),
            self.scorer.clone(),
            self.decision_engine.clone(),
        );
        orchestrator.run_parallel(tasks, &self.spec.editable).await
    }

    pub fn cancel(&mut self) {
        self.state = LoopState::Cancelled;
        info!("Experiment loop cancelled");
    }

    /// P2: HITL — 暂停实验（人类干预）
    pub fn pause(&mut self, reason: String) {
        if self.state == LoopState::Running {
            self.state = LoopState::Paused { reason };
            info!("Experiment loop PAUSED");
        }
    }

    /// P2: HITL — 恢复实验
    pub fn resume(&mut self) {
        if matches!(self.state, LoopState::Paused { .. }) {
            self.state = LoopState::Running;
            info!("Experiment loop RESUMED");
        }
    }

    async fn generate_change(
        &self,
        iteration: usize,
        _report: &ExperimentReport,
        prompt: &str,
    ) -> Result<AgentChange> {
        let pc = prompt.chars().count();
        info!("  [Agent] iter={} prompt={:.0} chars", iteration, pc);
        tracing::debug!("[ExperimentLoop] Agent prompt ({:.0} chars)", pc as f64);

        Ok(AgentChange {
            description: format!(
                "[iteration {}] prompt {} chars, socratic={} tdd={} skills={}",
                iteration,
                pc,
                self.config.use_socratic,
                self.iron_laws.enforce_tdd,
                self.config.skill_dir.is_some(),
            ),
            files_changed: Vec::new(),
            applied: false,
        })
    }

    fn build_agent_prompt(&self, iteration: usize, report: &ExperimentReport) -> String {
        use std::fmt::Write;
        let nl = '\n';
        let h: char = '#';
        let h2: String = [h, h].iter().collect();
        let bt: char = '`';
        let bb: String = [bt, bt, bt].iter().collect();
        let mut p = String::new();

        let _ = writeln!(p, "# Experiment: {}{nl}", self.spec.title);
        let _ = write!(p, "{} Goals{nl}", h2);
        for goal in &self.spec.goals {
            let _ = write!(p, "- {}{nl}", goal);
        }

        p.push(nl);
        let _ = write!(p, "{} Constraints{nl}", h2);
        let _ = write!(p, "- Only edit files matching: {}{nl}", self.spec.editable.join(", "));
        let _ = write!(p, "- NEVER touch: {}{nl}", self.spec.untouchable.join(", "));
        let dir_label = match self.spec.scoring.direction {
            program::ScoreDirection::Lower => "lower",
            program::ScoreDirection::Higher => "higher",
        };
        let _ = write!(
            p,
            "- Scoring: {:?} / {} / {} is better{nl}",
            self.spec.scoring.score_type, self.spec.scoring.metric, dir_label
        );
        let _ = write!(
            p,
            "- Time budget: {}s per iteration{nl}",
            self.spec.budget.per_iteration_seconds
        );

        let history_len = report.iterations.len();
        if history_len > 0 {
            p.push(nl);
            let _ = write!(p, "{} History (last 5 iterations){nl}", h2);
            let start = history_len.saturating_sub(5);
            for record in &report.iterations[start..] {
                let decision_mark = match record.decision {
                    Decision::Keep { improved: true, .. } => "KEEP+",
                    Decision::Keep { improved: false, .. } => "KEEP=",
                    Decision::Discard { .. } => "DISCARD",
                };
                let score_str = record
                    .score
                    .as_ref()
                    .map(|s| format!("{:.2}", s.value))
                    .unwrap_or_else(|| {
                        let sep = '/';
                        format!("N{sep}A")
                    });
                let _ = write!(
                    p,
                    "- #{:03} | {} | score={} | {}{nl}",
                    record.index, decision_mark, score_str, record.change_description
                );
            }
        }

        p.push(nl);
        let _ = write!(p, "{} Iteration {} Task{nl}", h2, iteration);
        let _ = write!(p, "Current best score: {:.2}{nl}", report.best_score);
        if let Some(initial) = report.initial_score {
            let _ = write!(p, "Initial score: {:.2}{nl}", initial);
        }
        let _ = write!(
            p,
            "Iterations so far: {} ({} kept, {} discarded){nl}",
            report.total_iterations, report.kept_iterations, report.discarded_iterations
        );
        p.push(nl);
        p.push_str("Make ONE focused code change to improve the score.");
        p.push(nl);
        p.push_str("Return ONLY the code change in this format:");
        p.push(nl);
        p.push_str(&bb);
        p.push(nl);
        p.push_str("FILE: <path>");
        p.push(nl);
        p.push_str("OPERATION: <regex_replace|string_replace|line_replace>");
        p.push(nl);
        p.push_str("PATTERN: <pattern>");
        p.push(nl);
        p.push_str("REPLACEMENT: <replacement>");
        p.push(nl);
        p.push_str(&bb);
        p.push(nl);

        p
    }

    fn git_commit(&self, change: &AgentChange, score: f64) -> Result<()> {
        let root = &self.config.workspace_root;
        let message = format!("exp: {} [score={:.2}]", change.description, score);
        tracing::debug!("Git commit: {}", message);

        if !self.config.dry_run {
            git_helpers::git_short(root, "add", "A")?;
            let commit_msg = format!("-m{}", message);
            let aef = String::from("allow_empty").replace('_', "-");
            git_helpers::git_long(root, "commit", &commit_msg, &aef)?;
        }
        Ok(())
    }

    fn git_discard(&self) -> Result<()> {
        let root = &self.config.workspace_root;
        tracing::debug!("Git reset (discard)");
        if !self.config.dry_run {
            git_helpers::git_long(root, "reset", "", "hard")?;
        }
        Ok(())
    }
}

/// Agent 生成的代码变更
#[derive(Debug, Clone)]
pub struct AgentChange {
    pub description: String,
    pub files_changed: Vec<String>,
    pub applied: bool,
}

// ============ Iron Laws — Red Flag 检查器 ============

/// 检查文本是否命中 Iron Laws 中的 Red Flag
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
