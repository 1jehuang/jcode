//! # Hub-and-Spoke 并行实验编排器
//!
//! 借鉴 codex-autoresearch 的并行架构：
//!
//! ```text
//! Orchestrator (主 worktree, 生成 N 个假设)
//!    ├── Spawn Worker-A → 独立 worktree → 验证假设A
//!    ├── Spawn Worker-B → 独立 worktree → 验证假设B
//!    └── Spawn Worker-C → 独立 worktree → 验证假设C
//!               │
//!         结果收集 + diff_rank 排序
//!               │
//!      best → cherry-pick 回主分支
//!      all fail → discard (reset)
//! ```
//!
//! ## 资源感知并行
//!
//! max_workers = min(config_max, floor(cpu_cores / 2), 3)

use crate::decision::DecisionEngine;
use crate::program::ProgramSpec;
use crate::scoring::Scorer;
use crate::worktree::{WorktreeConfig, WorktreeManager, WorkerResult, WorkerStatus};
use anyhow::Result;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Semaphore;
use tracing::{info, warn};

/// 并行编排器配置
#[derive(Debug, Clone)]
pub struct OrchestratorConfig {
    /// 主仓库路径
    pub main_repo: PathBuf,
    /// Worker 基础目录
    pub workers_dir: PathBuf,
    /// 最大并行 Worker 数（0=自动）
    pub max_workers: usize,
}

impl Default for OrchestratorConfig {
    fn default() -> Self {
        Self {
            main_repo: PathBuf::from("."),
            workers_dir: PathBuf::from("../carpai-exp-workers"),
            max_workers: 0,
        }
    }
}

/// 单个 Worker 任务
#[derive(Debug, Clone)]
pub struct WorkerTask {
    /// Worker ID
    pub id: String,
    /// 假设描述
    pub hypothesis: String,
    /// 实验计划（要应用的代码变更）
    pub edit_plan: Option<String>,
}

/// 并行实验编排器
pub struct ParallelOrchestrator {
    config: OrchestratorConfig,
    spec: ProgramSpec,
    scorer: Scorer,
    decision_engine: DecisionEngine,
}

impl ParallelOrchestrator {
    pub fn new(config: OrchestratorConfig, spec: ProgramSpec, scorer: Scorer, decision_engine: DecisionEngine) -> Self {
        info!(
            "Orchestrator initialized: max_workers={} (auto={})",
            config.max_workers,
            config.max_workers == 0
        );
        Self { config, spec, scorer, decision_engine }
    }

    /// 运行 n 个 Worker 并行实验
    ///
    /// 流程:
    /// 1. 生成 N 个 Worker 任务
    /// 2. 为每个 Worker 创建独立 worktree
    /// 3. 在每个 worktree 中执行假设验证
    /// 4. 收集结果
    /// 5. 按 diff_rank 排序选最优
    /// 6. cherry-pick 最优结果到主仓库
    /// 7. 清理所有 worktree
    pub async fn run_parallel(
        &self,
        tasks: Vec<WorkerTask>,
        editable_files: &[String],
    ) -> Result<Vec<WorkerResult>> {
        let max_w = if self.config.max_workers == 0 {
            WorktreeManager::compute_max_workers(3)
        } else {
            self.config.max_workers.min(3)
        };

        info!("Parallel experiment: {} tasks, {} workers max", tasks.len(), max_w);

        // 创建工作目录
        std::fs::create_dir_all(&self.config.workers_dir)?;

        let wm = WorktreeManager::new(WorktreeConfig {
            main_repo: self.config.main_repo.clone(),
            workers_dir: self.config.workers_dir.clone(),
            max_workers: max_w,
            prefix: "exp-worker".to_string(),
        });

        // Semaphore 控制并行度
        let sem = Arc::new(Semaphore::new(max_w));
        let mut handles = Vec::new();

        for task in tasks {
            let sem = sem.clone();
            let wm_config = WorktreeConfig {
                main_repo: self.config.main_repo.clone(),
                workers_dir: self.config.workers_dir.clone(),
                max_workers: max_w,
                prefix: "exp-worker".to_string(),
            };
            let main_repo = self.config.main_repo.clone();
            let editable = editable_files.to_vec();
            let scorer_config = self.spec.scoring.clone();

            handles.push(tokio::spawn(async move {
                let _permit = sem.acquire().await.unwrap();
                info!("Worker {} started", task.id);

                let wm = WorktreeManager::new(wm_config);
                let result = run_single_worker(
                    &wm,
                    &task,
                    &main_repo,
                    &editable,
                    &scorer_config,
                ).await;

                let _ = wm.cleanup_worktree(&task.id);

                match &result {
                    Ok(r) => info!("Worker {} done: status={:?} score={}", task.id, r.status, r.score),
                    Err(e) => warn!("Worker {} failed: {}", task.id, e),
                }

                result
            }));
        }

        // 收集结果
        let mut results = Vec::new();
        for handle in handles {
            match handle.await {
                Ok(Ok(worker_result)) => results.push(worker_result),
                Ok(Err(e)) => {
                    warn!("Worker error: {}", e);
                }
                Err(e) => {
                    warn!("Worker panicked: {}", e);
                }
            }
        }

        // 选最优并合并
        if !results.is_empty() {
            let lower_is_better = matches!(
                self.spec.scoring.direction,
                crate::program::ScoreDirection::Lower
            );
            if let Some(best) = crate::worktree::select_best_worker(&results, lower_is_better) {
                info!(
                    "Best worker: {} (score={}, diff={})",
                    best.worker_id, best.score, best.diff_size
                );

                // Cherry-pick 回主仓库
                let best_path = self.config.workers_dir.join(&best.worker_id);
                if best_path.exists() && best.commit_hash.is_some() {
                    if let Err(e) = WorktreeManager::merge_worktree(
                        &best_path,
                        &self.config.main_repo,
                    ) {
                        warn!("Cherry-pick failed: {}", e);
                    }
                }
            }
        }

        Ok(results)
    }

    /// 清理残留
    pub fn cleanup(&self) {
        let wm = WorktreeManager::new(WorktreeConfig {
            main_repo: self.config.main_repo.clone(),
            workers_dir: self.config.workers_dir.clone(),
            max_workers: 3,
            prefix: "exp-worker".to_string(),
        });
        wm.cleanup_all();
    }
}

/// 在单个 Worker 中执行假设验证
async fn run_single_worker(
    wm: &WorktreeManager,
    task: &WorkerTask,
    main_repo: &PathBuf,
    _editable: &[String],
    scoring: &crate::program::ScoringRule,
) -> Result<WorkerResult> {
    // Step 1: 创建 worktree
    let worktree_path = wm.create_worktree(&task.id)?;

    info!("  Worker {}: worktree at {}", task.id, worktree_path.display());

    // Step 2: 应用代码变更（如果有 edit_plan）
    let edited = if let Some(_plan) = &task.edit_plan {
        // TODO: 将 edit_plan 解析为实际的代码变更
        // 当前：记录假设标记
        let readme = worktree_path.join("README.md");
        let _ = std::fs::write(
            &readme,
            format!("Worker {}: {}\n", task.id, task.hypothesis),
        );
        true
    } else {
        false
    };

    // Step 3: 运行评分
    let score_result = {
        let root_str = worktree_path.to_str().unwrap_or(".");
        let scorer = Scorer::new(scoring.clone());
        scorer.score(root_str).await
    };

    // Step 4: Git 提交
    let commit_hash = if edited {
        wm.commit_worktree(&worktree_path, &format!("exp: {}", task.hypothesis))?
    } else {
        None
    };

    // Step 5: 统计 diff
    let diff_size = if edited {
        WorktreeManager::count_diff_lines(&worktree_path).unwrap_or(0)
    } else {
        0
    };

    // Step 6: 构建结果
    match score_result {
        Ok(score) => {
            let passed = score.details.passed;
            Ok(WorkerResult {
                worker_id: task.id.clone(),
                hypothesis: task.hypothesis.clone(),
                score: score.value,
                diff_size,
                commit_hash,
                guard_passed: passed,
                details: format!(
                    "errors={} warnings={}",
                    score.details.errors, score.details.warnings
                ),
                status: if passed { WorkerStatus::Success } else { WorkerStatus::Failed },
            })
        }
        Err(e) => {
            Ok(WorkerResult {
                worker_id: task.id.clone(),
                hypothesis: task.hypothesis.clone(),
                score: f64::MAX,
                diff_size,
                commit_hash,
                guard_passed: false,
                details: format!("scoring error: {}", e),
                status: WorkerStatus::Crashed,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_orchestrator_defaults() {
        let config = OrchestratorConfig::default();
        assert_eq!(config.max_workers, 0);
        assert_eq!(config.workers_dir, PathBuf::from("../carpai-exp-workers"));
    }
}
