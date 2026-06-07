//! ExperimentLoop — 对标 karpathy/autoresearch 自主实验循环
//!
//! 核心公式 (AutoResearch 50K⭐):
//!   program.md → Agent改代码 → 固定时间预算执行 → 客观指标 → 保留/回滚 → loop
//!
//! CarpAI 实现:
//!   experiment.md → Agent改代码 → cargo check+test → objective_score → keep/rollback → loop
//!
//! 与 AutoResearch 的对应:
//!   program.md        ≈ experiment.md (实验宪章)
//!   train.py          ≈ 目标代码文件
//!   5分钟训练          ≈ 固定时间预算 (可配)
//!   val_bpb            ≈ objective_score (用户定义)
//!   保留/回滚           ≈ git stash / git checkout

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tracing::{info, warn};

// ── Experiment Constitution (对标 program.md) ──

/// 实验宪章 — 用户定义目标、约束、指标
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExperimentConstitution {
    /// 实验名称
    pub name: String,
    /// 实验目标 (人类语言)
    pub goal: String,
    /// 成功标准 (客观, 可量化)
    pub success_criteria: Vec<Criterion>,
    /// 最大迭代次数
    pub max_iterations: u32,
    /// 每轮最大时间 (秒)
    pub time_budget_secs: u32,
    /// 目标文件 (Agent 可修改的文件)
    pub target_files: Vec<String>,
    /// 只读文件 (Agent 可读但不可改)
    pub read_only_files: Vec<String>,
    /// 验证命令 (如 "cargo check", "cargo test")
    pub verify_commands: Vec<String>,
    /// 评估命令 (输出客观指标)
    pub eval_command: Option<String>,
    /// 实验历史 (自动填充)
    pub history: Vec<ExperimentRound>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Criterion {
    /// 指标名称
    pub metric: String,
    /// 期望方向 (Minimize | Maximize | Match)
    pub direction: MetricDirection,
    /// 目标值
    pub target: f64,
    /// 单位
    pub unit: String,
    /// 当前最佳值
    pub best_so_far: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum MetricDirection {
    Minimize,  // 越小越好 (error rate, latency, bpb)
    Maximize,  // 越大越好 (accuracy, coverage, score)
    Match,     // 精确匹配 (pass/fail, count)
}

impl MetricDirection {
    pub fn is_better(&self, current: f64, best: Option<f64>) -> bool {
        match best {
            None => true,
            Some(b) => match self {
                Self::Minimize => current < b,
                Self::Maximize => current > b,
                Self::Match => (current - b).abs() < 0.001,
            },
        }
    }
}

/// 单轮实验记录
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExperimentRound {
    pub round: u32,
    pub timestamp: String,
    pub duration_secs: f64,
    /// 本轮做了什么修改
    pub changes: String,
    /// 验证结果
    pub verified: bool,
    /// 评估指标值
    pub metrics: HashMap<String, f64>,
    /// 整体分数
    pub score: f64,
    /// 是否保留本轮修改
    pub kept: bool,
    /// 备注
    pub notes: String,
}

// ── ExperimentLoop 引擎 ──

pub struct ExperimentLoop {
    /// 实验宪章
    pub constitution: ExperimentConstitution,
    /// 工作目录
    pub workspace: PathBuf,
    /// 总耗时
    pub total_elapsed: Duration,
}

impl ExperimentLoop {
    /// 从 experiment.md 加载实验宪章
    pub fn load(workspace: &PathBuf) -> Result<Self, String> {
        let exp_path = workspace.join(".carpai").join("experiment.md");
        let content = std::fs::read_to_string(&exp_path)
            .map_err(|e| format!("Cannot read experiment.md: {}. Create .carpai/experiment.md first.", e))?;

        let constitution = Self::parse_experiment_md(&content)?;
        Ok(Self {
            constitution,
            workspace: workspace.clone(),
            total_elapsed: Duration::ZERO,
        })
    }

    /// 新建实验宪章 (写入 experiment.md)
    pub fn create(
        workspace: &PathBuf,
        name: &str,
        goal: &str,
        criteria: Vec<Criterion>,
        max_iterations: u32,
        time_budget_secs: u32,
        target_files: Vec<String>,
        verify_commands: Vec<String>,
        eval_command: Option<String>,
    ) -> Result<Self, String> {
        let exp_dir = workspace.join(".carpai");
        std::fs::create_dir_all(&exp_dir).map_err(|e| e.to_string())?;

        let constitution = ExperimentConstitution {
            name: name.to_string(),
            goal: goal.to_string(),
            success_criteria: criteria,
            max_iterations,
            time_budget_secs,
            target_files: target_files.clone(),
            read_only_files: vec![],
            verify_commands,
            eval_command,
            history: Vec::new(),
        };

        // 写入 experiment.md
        let md = Self::render_experiment_md(&constitution);
        std::fs::write(exp_dir.join("experiment.md"), &md)
            .map_err(|e| e.to_string())?;

        Ok(Self {
            constitution,
            workspace: workspace.clone(),
            total_elapsed: Duration::ZERO,
        })
    }

    /// 主循环: 迭代→验证→评估→保留/回滚
    pub async fn run(&mut self) -> Result<ExperimentResult, String> {
        let start = Instant::now();
        info!("🔬 ExperimentLoop: '{}' — {} iterations, {}s budget/round",
            self.constitution.name, self.constitution.max_iterations, self.constitution.time_budget_secs);

        let mut best_score = f64::NEG_INFINITY;
        let mut best_round = 0u32;
        let mut rounds_completed = 0u32;
        let mut improvements = 0u32;

        for round in 1..=self.constitution.max_iterations {
            let round_start = Instant::now();

            // ── Step 1: 验证 (固定时间预算) ──
            info!("  🔄 Round {}/{}", round, self.constitution.max_iterations);
            let verified = self.run_verification(round).await;

            if !verified {
                warn!("  ❌ Round {}: verification failed, rolling back", round);
                self.constitution.history.push(ExperimentRound {
                    round, timestamp: chrono::Utc::now().to_rfc3339(),
                    duration_secs: round_start.elapsed().as_secs_f64(),
                    changes: "verification failed".into(),
                    verified: false,
                    metrics: HashMap::new(),
                    score: 0.0,
                    kept: false,
                    notes: "Rolled back — verification failed".into(),
                });
                self.rollback().await;
                continue;
            }

            // ── Step 2: 评估 (客观指标) ──
            let (metrics, score) = self.run_evaluation(round).await;
            let is_improvement = score > best_score;

            if is_improvement {
                improvements += 1;
                best_score = score;
                best_round = round;
                info!("  🎯 Round {}: NEW BEST! score={:.4} (prev={:.4})", round, score, best_score);
            } else {
                info!("  📉 Round {}: score={:.4} (best={:.4} at round {})", round, score, best_score, best_round);
            }

            let kept = is_improvement;
            let changes = if kept { format!("kept (score {:.4} > {:.4})", score, best_score) }
                else { format!("rolled back (score {:.4} ≤ {:.4})", score, best_score) };

            self.constitution.history.push(ExperimentRound {
                round, timestamp: chrono::Utc::now().to_rfc3339(),
                duration_secs: round_start.elapsed().as_secs_f64(),
                changes,
                verified: true,
                metrics: metrics.clone(),
                score,
                kept,
                notes: String::new(),
            });

            if !kept {
                self.rollback().await;
            } else {
                // 更新 success_criteria 中的 best_so_far
                for (metric_name, value) in &metrics {
                    for crit in self.constitution.success_criteria.iter_mut() {
                        if &crit.metric == metric_name {
                            crit.best_so_far = Some(*value);
                        }
                    }
                }
            }

            rounds_completed = round;

            // 时间预算保护
            let elapsed = round_start.elapsed();
            if elapsed.as_secs() > self.constitution.time_budget_secs as u64 {
                warn!("  ⏰ Round {} exceeded time budget ({:.1}s > {}s)", round, elapsed.as_secs_f64(), self.constitution.time_budget_secs);
            }

            // 早停: 所有 criteria 达到目标
            if self.all_criteria_met() {
                info!("  🏁 All success criteria met at round {}!", round);
                break;
            }
        }

        self.total_elapsed = start.elapsed();

        // ── 保存实验历史 ──
        self.save_history();

        let result = ExperimentResult {
            name: self.constitution.name.clone(),
            rounds_completed,
            improvements,
            best_score,
            best_round,
            criteria_met: self.all_criteria_met(),
            total_elapsed_secs: self.total_elapsed.as_secs_f64(),
            history: self.constitution.history.clone(),
        };

        info!("✅ ExperimentLoop done: {} rounds, {} improvements, best={:.4}, elapsed={:.0}s",
            rounds_completed, improvements, best_score, self.total_elapsed.as_secs_f64());

        Ok(result)
    }

    // ── 内部方法 ──

    async fn run_verification(&self, _round: u32) -> bool {
        for cmd in &self.constitution.verify_commands {
            // 简化: 执行验证命令，返回是否通过
            let output = tokio::process::Command::new("sh")
                .args(["-c", cmd])
                .current_dir(&self.workspace)
                .output().await;

            match output {
                Ok(o) if o.status.success() => continue,
                _ => return false,
            }
        }
        true
    }

    async fn run_evaluation(&self, _round: u32) -> (HashMap<String, f64>, f64) {
        let mut metrics = HashMap::new();
        let mut total_score = 0.0f64;
        let mut count = 0u32;
        let criteria_count = self.constitution.success_criteria.len() as u32;

        // 执行 eval_command 获取指标
        if let Some(ref eval_cmd) = self.constitution.eval_command {
            if let Ok(output) = tokio::process::Command::new("sh")
                .args(["-c", eval_cmd])
                .current_dir(&self.workspace)
                .output().await
            {
                let stdout = String::from_utf8_lossy(&output.stdout);
                // 尝试解析 "METRIC=VALUE" 格式
                for line in stdout.lines() {
                    if let Some((key, val)) = line.split_once('=') {
                        if let Ok(v) = val.trim().parse::<f64>() {
                            metrics.insert(key.trim().to_string(), v);
                        }
                    }
                }
            }
        }

        // 计算综合分数
        for crit in &self.constitution.success_criteria {
            count += 1;
            if let Some(value) = metrics.get(&crit.metric) {
                let normalized = match crit.direction {
                    MetricDirection::Minimize => {
                        if *value <= crit.target { 1.0 }
                        else { crit.target / value.max(1e-9) }
                    }
                    MetricDirection::Maximize => {
                        if *value >= crit.target { 1.0 }
                        else { value / crit.target.max(1e-9) }
                    }
                    MetricDirection::Match => {
                        if (*value - crit.target).abs() < 0.001 { 1.0 } else { 0.0 }
                    }
                };
                total_score += normalized;
            }
        }

        let score = if count > 0 { total_score / count as f64 } else { 0.0 };
        // 如果没有 criteria，默认只要验证通过就给 0.5 分
        let final_score = if criteria_count == 0 { 0.5 } else { score };

        (metrics, final_score)
    }

    async fn rollback(&self) {
        // git stash 恢复未提交的修改
        let _ = tokio::process::Command::new("git")
            .args(["-C", &self.workspace.to_string_lossy(), "checkout", "--", "."])
            .output().await;
    }

    fn all_criteria_met(&self) -> bool {
        if self.constitution.success_criteria.is_empty() { return false; }
        self.constitution.success_criteria.iter().all(|c| {
            if let Some(best) = c.best_so_far {
                match c.direction {
                    MetricDirection::Minimize => best <= c.target,
                    MetricDirection::Maximize => best >= c.target,
                    MetricDirection::Match => (best - c.target).abs() < 0.001,
                }
            } else { false }
        })
    }

    fn save_history(&self) {
        let path = self.workspace.join(".carpai").join("experiment_history.json");
        if let Ok(json) = serde_json::to_string_pretty(&self.constitution) {
            let _ = std::fs::write(&path, json);
        }
    }

    // ── experiment.md 解析/渲染 ──

    fn parse_experiment_md(content: &str) -> Result<ExperimentConstitution, String> {
        let mut name = String::new();
        let mut goal = String::new();
        let mut criteria = Vec::new();
        let mut max_iter = 10u32;
        let mut time_budget = 300u32;
        let mut target_files = Vec::new();
        let mut verify_cmds = Vec::new();
        let mut eval_cmd = None;

        let mut section = "";
        for line in content.lines() {
            let t = line.trim();
            if t.starts_with("# ") { name = t[2..].trim().to_string(); section = "header"; }
            else if t.starts_with("## Goal") { section = "goal"; }
            else if t.starts_with("## Success Criteria") { section = "criteria"; }
            else if t.starts_with("## Config") { section = "config"; }
            else if t.starts_with("## Target Files") { section = "files"; }
            else if t.starts_with("## Verify") { section = "verify"; }
            else if t.starts_with("## Evaluate") { section = "eval"; }
            else if t.is_empty() { continue; }
            else {
                match section {
                    "goal" => goal.push_str(t);
                    "criteria" if t.starts_with("- ") => {
                        if let Some(c) = Self::parse_criterion(&t[2..]) {
                            criteria.push(c);
                        }
                    }
                    "config" if t.contains("max_iterations") => {
                        if let Some(v) = t.split('=').nth(1) { max_iter = v.trim().parse().unwrap_or(10); }
                    }
                    "config" if t.contains("time_budget_secs") => {
                        if let Some(v) = t.split('=').nth(1) { time_budget = v.trim().parse().unwrap_or(300); }
                    }
                    "files" if t.starts_with("- ") => {
                        target_files.push(t[2..].trim().to_string());
                    }
                    "verify" if t.starts_with("- ") => {
                        verify_cmds.push(t[2..].trim().to_string());
                    }
                    "eval" if t.starts_with("- ") => {
                        eval_cmd = Some(t[2..].trim().to_string());
                    }
                    _ => {}
                }
            }
        }

        Ok(ExperimentConstitution {
            name, goal, success_criteria: criteria,
            max_iterations: max_iter, time_budget_secs: time_budget,
            target_files, read_only_files: vec![],
            verify_commands: verify_cmds, eval_command: eval_cmd,
            history: Vec::new(),
        })
    }

    fn parse_criterion(line: &str) -> Option<Criterion> {
        // 格式: metric_name: [minimize|maximize|match] <target> <unit>
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 4 { return None; }
        let metric = parts[0].trim_end_matches(':').to_string();
        let dir_str = parts[1].trim_matches(|c| c == '[' || c == ']');
        let direction = match dir_str {
            "minimize" => MetricDirection::Minimize,
            "maximize" => MetricDirection::Maximize,
            "match" => MetricDirection::Match,
            _ => return None,
        };
        let target = parts[2].parse::<f64>().ok()?;
        let unit = parts[3].to_string();
        Some(Criterion { metric, direction, target, unit, best_so_far: None })
    }

    fn render_experiment_md(constitution: &ExperimentConstitution) -> String {
        let mut md = format!("# {}\n\n## Goal\n{}\n\n## Success Criteria\n", constitution.name, constitution.goal);
        for c in &constitution.success_criteria {
            md.push_str(&format!("- {}: [{}] {} {}\n", c.metric,
                match c.direction { MetricDirection::Minimize=>"minimize", MetricDirection::Maximize=>"maximize", MetricDirection::Match=>"match" },
                c.target, c.unit));
        }
        md.push_str(&format!("\n## Config\n- max_iterations={}\n- time_budget_secs={}\n\n## Target Files\n", constitution.max_iterations, constitution.time_budget_secs));
        for f in &constitution.target_files { md.push_str(&format!("- {}\n", f)); }
        md.push_str("\n## Verify\n");
        for c in &constitution.verify_commands { md.push_str(&format!("- {}\n", c)); }
        md.push_str("\n## Evaluate\n");
        if let Some(ref eval) = constitution.eval_command { md.push_str(&format!("- {}\n", eval)); }
        md.push_str("\n## History\n_(auto-populated by ExperimentLoop)_\n");
        md
    }

    /// 生成实验结果摘要报告
    pub fn report(&self) -> String {
        let mut r = format!("# Experiment: {}\n\n", self.constitution.name);
        r.push_str(&format!("**Goal**: {}\n\n", self.constitution.goal));
        r.push_str("| Round | Score | Kept | Duration | Notes |\n");
        r.push_str("|-------|-------|------|----------|-------|\n");
        for h in &self.constitution.history {
            r.push_str(&format!("| {} | {:.4} | {} | {:.1}s | {} |\n",
                h.round, h.score, if h.kept {"✅"} else {"❌"}, h.duration_secs, h.changes));
        }
        r.push_str(&format!("\n**Total**: {} rounds, {:.0}s elapsed\n",
            self.constitution.history.len(), self.total_elapsed.as_secs_f64()));
        r
    }
}

#[derive(Debug, Clone)]
pub struct ExperimentResult {
    pub name: String,
    pub rounds_completed: u32,
    pub improvements: u32,
    pub best_score: f64,
    pub best_round: u32,
    pub criteria_met: bool,
    pub total_elapsed_secs: f64,
    pub history: Vec<ExperimentRound>,
}

// ── 全局单例 ──

static EXPERIMENT_LOOP: std::sync::OnceLock<Arc<Mutex<Option<ExperimentLoop>>>> = std::sync::OnceLock::new();

pub fn global_experiment() -> &'static Arc<Mutex<Option<ExperimentLoop>>> {
    EXPERIMENT_LOOP.get_or_init(|| Arc::new(Mutex::new(None)))
}

pub fn init_experiment(loop_engine: ExperimentLoop) {
    if let Ok(mut guard) = global_experiment().lock() {
        *guard = Some(loop_engine);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_criterion_is_better() {
        let min = MetricDirection::Minimize;
        assert!(min.is_better(0.5, Some(1.0)));
        assert!(!min.is_better(1.5, Some(1.0)));
        assert!(min.is_better(0.5, None));

        let max = MetricDirection::Maximize;
        assert!(max.is_better(1.5, Some(1.0)));
        assert!(!max.is_better(0.5, Some(1.0)));
        assert!(max.is_better(0.5, None));
    }

    #[test]
    fn test_parse_experiment_md() {
        let md = r#"# Test Experiment

## Goal
Reduce compile time

## Success Criteria
- compile_time: [minimize] 5.0 seconds

## Config
- max_iterations=3
- time_budget_secs=60

## Target Files
- src/main.rs

## Verify
- cargo check

## Evaluate
- echo compile_time=3.2

## History
_(auto-populated by ExperimentLoop)_
"#;
        let constitution = ExperimentLoop::parse_experiment_md(md).unwrap();
        assert_eq!(constitution.name, "Test Experiment");
        assert_eq!(constitution.max_iterations, 3);
        assert_eq!(constitution.time_budget_secs, 60);
        assert_eq!(constitution.target_files.len(), 1);
        assert_eq!(constitution.success_criteria.len(), 1);
        assert_eq!(constitution.success_criteria[0].metric, "compile_time");
        assert_eq!(constitution.success_criteria[0].target, 5.0);
    }

    #[test]
    fn test_render_experiment_md_roundtrip() {
        let constitution = ExperimentConstitution {
            name: "Test".into(), goal: "Test goal".into(),
            success_criteria: vec![Criterion { metric: "accuracy".into(), direction: MetricDirection::Maximize, target: 0.95, unit: "%".into(), best_so_far: None }],
            max_iterations: 5, time_budget_secs: 120,
            target_files: vec!["src/lib.rs".into()], read_only_files: vec![],
            verify_commands: vec!["cargo check".into()], eval_command: Some("cargo test -- --nocapture".into()),
            history: vec![],
        };
        let md = ExperimentLoop::render_experiment_md(&constitution);
        let parsed = ExperimentLoop::parse_experiment_md(&md).unwrap();
        assert_eq!(parsed.name, "Test");
        assert_eq!(parsed.max_iterations, 5);
    }

    #[tokio::test]
    async fn test_evaluation_with_metrics() {
        let tmp = std::env::temp_dir().join("carpai_exp_test");
        let _ = std::fs::create_dir_all(&tmp);
        let constitution = ExperimentConstitution {
            name: "eval_test".into(), goal: "test".into(),
            success_criteria: vec![Criterion { metric: "score".into(), direction: MetricDirection::Maximize, target: 50.0, unit: "%".into(), best_so_far: None }],
            max_iterations: 1, time_budget_secs: 10,
            target_files: vec![], read_only_files: vec![],
            verify_commands: vec!["echo ok".into()],
            eval_command: Some("echo score=75.0".into()),
            history: vec![],
        };
        let mut loop_engine = ExperimentLoop { constitution, workspace: tmp.clone(), total_elapsed: Duration::ZERO };
        let result = loop_engine.run().await.unwrap();
        assert_eq!(result.rounds_completed, 1);
        assert!(result.best_score > 0.5);
        assert!(result.history.len() == 1);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
