//! # 需求追溯链
//!
//! P2: 建立 Requirement → PlanStep → CodeDiff 的可追溯链接。
//! 让每个代码变更都能回答"这个变更实现了哪个需求"。

use crate::program::MicroTask;
use crate::report::IterationRecord;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// 追溯条目
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceEntry {
    /// 条目唯一 ID
    pub id: String,
    /// 关联的需求/目标 ID
    pub requirement_id: Option<String>,
    /// 关联的微任务 ID
    pub micro_task_id: Option<String>,
    /// 迭代编号
    pub iteration: usize,
    /// 变更描述
    pub change_description: String,
    /// 修改的文件
    pub files_changed: Vec<String>,
    /// 评分变化
    pub score_delta: Option<f64>,
    /// 决策结果
    pub decision: String,
    /// 时间戳
    pub timestamp: DateTime<Utc>,
    /// 额外标签
    pub tags: Vec<String>,
}

/// 需求追溯图
#[derive(Debug, Default)]
pub struct RequirementTraceGraph {
    entries: Vec<TraceEntry>,
    /// requirement_id → trace_ids
    by_requirement: HashMap<String, Vec<usize>>,
    /// micro_task_id → trace_ids
    by_micro_task: HashMap<String, Vec<usize>>,
    /// file_path → trace_ids
    by_file: HashMap<String, Vec<usize>>,
}

impl RequirementTraceGraph {
    pub fn new() -> Self {
        Self::default()
    }

    /// 从迭代记录创建追溯条目
    pub fn record_iteration(
        &mut self,
        record: &IterationRecord,
        micro_tasks: &[MicroTask],
        goals: &[String],
    ) {
        let req_id = goals.first().cloned();
        let task_id = micro_tasks
            .iter()
            .find(|mt| {
                mt.target_file.as_ref().map_or(false, |f| {
                    record.files_changed.iter().any(|cf| cf.contains(f))
                })
            })
            .map(|mt| mt.id.clone());

        let score_delta = record.score.as_ref().map(|s| s.value);
        let decision_str = format!("{:?}", record.decision);

        let entry = TraceEntry {
            id: format!("trace-{:04}", self.entries.len()),
            requirement_id: req_id,
            micro_task_id: task_id,
            iteration: record.index,
            change_description: record.change_description.clone(),
            files_changed: record.files_changed.clone(),
            score_delta,
            decision: decision_str,
            timestamp: record.timestamp,
            tags: Vec::new(),
        };

        let idx = self.entries.len();
        self.entries.push(entry);

        // 索引
        if let Some(ref rid) = self.entries[idx].requirement_id {
            self.by_requirement
                .entry(rid.clone())
                .or_default()
                .push(idx);
        }
        if let Some(ref mid) = self.entries[idx].micro_task_id {
            self.by_micro_task
                .entry(mid.clone())
                .or_default()
                .push(idx);
        }
        for f in &self.entries[idx].files_changed {
            self.by_file
                .entry(f.clone())
                .or_default()
                .push(idx);
        }
    }

    /// 查询某个需求的所有变更
    pub fn for_requirement(&self, req_id: &str) -> Vec<&TraceEntry> {
        self.by_requirement
            .get(req_id)
            .map(|indices| indices.iter().map(|&i| &self.entries[i]).collect())
            .unwrap_or_default()
    }

    /// 查询某个微任务的所有变更
    pub fn for_micro_task(&self, task_id: &str) -> Vec<&TraceEntry> {
        self.by_micro_task
            .get(task_id)
            .map(|indices| indices.iter().map(|&i| &self.entries[i]).collect())
            .unwrap_or_default()
    }

    /// 查询某个文件的所有变更
    pub fn for_file(&self, file: &str) -> Vec<&TraceEntry> {
        self.by_file
            .get(file)
            .map(|indices| indices.iter().map(|&i| &self.entries[i]).collect())
            .unwrap_or_default()
    }

    /// 所有条目
    pub fn all(&self) -> &[TraceEntry] {
        &self.entries
    }

    /// 条目数量
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 生成追溯报告（Markdown）
    pub fn to_markdown(&self) -> String {
        let mut md = String::new();
        md.push_str("# Requirement Trace Report\n\n");

        // 按需求汇总
        md.push_str("## By Requirement\n\n");
        for (req_id, indices) in &self.by_requirement {
            md.push_str(&format!("### {}\n\n", req_id));
            for &i in indices {
                let e = &self.entries[i];
                md.push_str(&format!(
                    "- #{:04} | iter {} | {} | {:?}\n",
                    e.id, e.iteration, e.change_description, e.score_delta
                ));
            }
            md.push('\n');
        }

        // 按微任务汇总
        if !self.by_micro_task.is_empty() {
            md.push_str("## By Micro Task\n\n");
            for (task_id, indices) in &self.by_micro_task {
                md.push_str(&format!("### {}\n\n", task_id));
                for &i in indices {
                    let e = &self.entries[i];
                    md.push_str(&format!(
                        "- #{:04} | iter {} | {} files\n",
                        e.id, e.iteration, e.files_changed.len()
                    ));
                }
                md.push('\n');
            }
        }

        // 统计
        md.push_str("## Stats\n\n");
        md.push_str(&format!("- Total traces: {}\n", self.entries.len()));
        md.push_str(&format!("- Requirements: {}\n", self.by_requirement.len()));
        md.push_str(&format!("- Micro tasks: {}\n", self.by_micro_task.len()));
        md.push_str(&format!("- Files tracked: {}\n", self.by_file.len()));

        md
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decision::Decision::Keep;
    use crate::report::IterationRecord;

    #[test]
    fn test_trace_graph_creation() {
        let graph = RequirementTraceGraph::new();
        assert!(graph.is_empty());
        assert_eq!(graph.len(), 0);
    }

    #[test]
    fn test_trace_graph_record() {
        let mut graph = RequirementTraceGraph::new();
        let record = IterationRecord {
            index: 1,
            timestamp: Utc::now(),
            change_description: "test change".to_string(),
            files_changed: vec!["src/lib.rs".to_string()],
            score: None,
            decision: Keep { improved: true, score: 0.5, delta: -0.1 },
        };
        let goals = vec!["reduce errors".to_string()];
        graph.record_iteration(&record, &[], &goals);
        assert_eq!(graph.len(), 1);
    }
}
