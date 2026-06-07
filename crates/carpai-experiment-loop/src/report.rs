//! # 实验报告生成器
//!
//! 将实验循环的结果生成为结构化报告（支持 text/markdown/json 格式）。

use crate::decision::{Decision, LoopStatus};
use crate::program::ProgramSpec;
use crate::scoring::ScoreResult;
use chrono::{DateTime, Utc};
use serde::Serialize;

/// 单次迭代记录
#[derive(Debug, Clone, Serialize)]
pub struct IterationRecord {
    /// 迭代序号（从 1 开始）
    pub index: usize,
    /// 时间戳
    pub timestamp: DateTime<Utc>,
    /// 变更描述
    pub change_description: String,
    /// 修改的文件列表
    pub files_changed: Vec<String>,
    /// 评分结果
    pub score: Option<ScoreResult>,
    /// 决策
    pub decision: Decision,
}

/// 完整实验报告
#[derive(Debug, Clone, Serialize)]
pub struct ExperimentReport {
    /// 实验标题
    pub title: String,
    /// 开始时间
    pub started_at: DateTime<Utc>,
    /// 结束时间
    pub ended_at: DateTime<Utc>,
    /// 总耗时（分钟）
    pub elapsed_minutes: f64,
    /// 运行状态
    pub status: LoopStatus,
    /// 总迭代数
    pub total_iterations: usize,
    /// 保留的迭代数
    pub kept_iterations: usize,
    /// 丢弃的迭代数
    pub discarded_iterations: usize,
    /// 最佳分值
    pub best_score: f64,
    /// 初始分值（第一次迭代）
    pub initial_score: Option<f64>,
    /// 改善幅度
    pub improvement: Option<f64>,
    /// 每次迭代的详细记录
    pub iterations: Vec<IterationRecord>,
    /// 协议摘要
    pub program_summary: String,
}

impl ExperimentReport {
    pub fn new(
        spec: &ProgramSpec,
        started_at: DateTime<Utc>,
        initial_score: Option<f64>,
    ) -> Self {
        Self {
            title: spec.title.clone(),
            started_at,
            ended_at: started_at,
            elapsed_minutes: 0.0,
            status: LoopStatus::Continue,
            total_iterations: 0,
            kept_iterations: 0,
            discarded_iterations: 0,
            best_score: initial_score.unwrap_or(0.0),
            initial_score,
            improvement: None,
            iterations: Vec::new(),
            program_summary: spec.goals.join("; "),
        }
    }

    /// 记录一次迭代
    pub fn record_iteration(&mut self, record: IterationRecord) {
        self.total_iterations += 1;
        match &record.decision {
            Decision::Keep { improved: true, .. } => {
                self.kept_iterations += 1;
                if let Some(ref score) = record.score {
                    self.best_score = score.value;
                }
            }
            Decision::Keep { improved: false, .. } => {
                self.kept_iterations += 1;
            }
            Decision::Discard { .. } => {
                self.discarded_iterations += 1;
            }
        }
        self.iterations.push(record);
    }

    /// 完成实验报告
    pub fn finish(&mut self, status: LoopStatus, ended_at: DateTime<Utc>) {
        self.status = status;
        self.ended_at = ended_at;
        self.elapsed_minutes =
            (ended_at - self.started_at).num_milliseconds() as f64 / 60_000.0;

        if let Some(initial) = self.initial_score {
            self.improvement = Some(initial - self.best_score);
        }
    }

    /// 输出纯文本报告
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("══════════════════════════════════════\n"));
        out.push_str(&format!("  Experiment: {}\n", self.title));
        out.push_str(&format!("══════════════════════════════════════\n\n"));
        out.push_str(&format!("Status:      {:?}\n", self.status));
        out.push_str(&format!(
            "Duration:    {:.1} min\n",
            self.elapsed_minutes
        ));
        out.push_str(&format!("Iterations:  {} total ({} kept, {} discarded)\n",
            self.total_iterations, self.kept_iterations, self.discarded_iterations));
        out.push_str(&format!("Best score:  {:.2}\n", self.best_score));
        if let Some(initial) = self.initial_score {
            out.push_str(&format!("Initial:     {:.2}\n", initial));
        }
        if let Some(improvement) = self.improvement {
            out.push_str(&format!("Improvement: {:.2}\n", improvement));
        }
        out.push_str(&format!("Program:     {}\n\n", self.program_summary));

        out.push_str("── Iterations ──\n");
        for record in &self.iterations {
            let decision_mark = match record.decision {
                Decision::Keep { improved: true, score, .. } => format!("✅ KEEP  ({:.2})", score),
                Decision::Keep { improved: false, score, .. } => format!("➖ KEEP  ({:.2})", score),
                Decision::Discard { score, .. } => format!("❌ DISCARD ({:.2})", score),
            };
            out.push_str(&format!(
                "  #{:03} | {} | {}\n",
                record.index,
                decision_mark,
                record.change_description
            ));
            if !record.files_changed.is_empty() {
                out.push_str(&format!("         files: {}\n", record.files_changed.join(", ")));
            }
        }

        out
    }

    /// 输出 JSON 报告
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".to_string())
    }
}
