//! # Git Worktree 隔离实验
//!
//! 借鉴 codex-autoresearch 的并行实验模式：
//! - 每个假设运行在独立的 `git worktree` 中
//! - Worker 隔离文件变更，互不干扰
//! - 结果合并时按 diff_rank（diff 越小越优）决胜
//!
//! ## 架构
//!
//! ```text
//! 主仓库 (main worktree)
//!    ├── ../exp-worker-a/  (branch: exp/worker-a)
//!    ├── ../exp-worker-b/  (branch: exp/worker-b)
//!    └── ../exp-worker-c/  (branch: exp/worker-c)
//! ```

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::process::Command;
use tracing::info;

/// Worktree Worker 配置
#[derive(Debug, Clone)]
pub struct WorktreeConfig {
    /// 主仓库路径
    pub main_repo: PathBuf,
    /// Worker 基础目录（worktree 创建在此）
    pub workers_dir: PathBuf,
    /// 最大并行 Worker 数（<= CPU 核心数/2）
    pub max_workers: usize,
    /// Worktree 前缀
    pub prefix: String,
}

impl Default for WorktreeConfig {
    fn default() -> Self {
        Self {
            main_repo: PathBuf::from("."),
            workers_dir: PathBuf::from("../carpai-exp-workers"),
            max_workers: 3,
            prefix: "exp-worker".to_string(),
        }
    }
}

/// Worker 执行结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerResult {
    /// Worker ID
    pub worker_id: String,
    /// 假设描述
    pub hypothesis: String,
    /// 执行得分
    pub score: f64,
    /// diff 体积（行数变化，用于决胜）
    pub diff_size: usize,
    /// commit hash
    pub commit_hash: Option<String>,
    /// 是否通过 guard 命令
    pub guard_passed: bool,
    /// 详细输出
    pub details: String,
    /// Worker 状态
    pub status: WorkerStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum WorkerStatus {
    Success,
    Failed,
    Crashed,
    Discarded,
}

/// Worktree 管理器
pub struct WorktreeManager {
    config: WorktreeConfig,
}

impl WorktreeManager {
    pub fn new(config: WorktreeConfig) -> Self {
        Self { config }
    }

    /// 按资源感知计算最大并行 Worker 数
    pub fn compute_max_workers(config_max: usize) -> usize {
        let cpu_cores = num_cpus::get();
        // min(config_max, floor(cpu_cores/2), 3)
        let cpu_limit = cpu_cores / 2;
        config_max.min(cpu_limit).min(3).max(1)
    }

    /// 创建单个 Worktree
    ///
    /// 执行 `git worktree add <dir> -b <branch>`
    pub fn create_worktree(&self, worker_id: &str) -> Result<PathBuf> {
        let worktree_path = self.config.workers_dir.join(worker_id);
        let branch = format!("{}/{}", self.config.prefix, worker_id);

        info!("  Creating worktree: {} (branch: {})", worktree_path.display(), branch);

        // 清理旧 worktree
        let _ = Command::new("git")
            .args(["worktree", "remove", "--force"])
            .arg(&worktree_path)
            .current_dir(&self.config.main_repo)
            .status();

        // 删除旧分支
        let _ = Command::new("git")
            .args(["branch", "-D"])
            .arg(&branch)
            .current_dir(&self.config.main_repo)
            .status();

        // 创建新 worktree
        let status = Command::new("git")
            .args(["worktree", "add"])
            .arg(&worktree_path)
            .args(["-b", &branch])
            .current_dir(&self.config.main_repo)
            .status()?;

        if !status.success() {
            // Fallback：detached worktree
            Command::new("git")
                .args(["worktree", "add", "--detach"])
                .arg(&worktree_path)
                .current_dir(&self.config.main_repo)
                .status()?;
        }

        Ok(worktree_path)
    }

    /// 在 Worktree 中执行命令并返回结果
    pub fn execute_in_worktree(
        worktree_path: &PathBuf,
        command: &str,
        args: &[&str],
    ) -> Result<std::process::Output> {
        let output = Command::new(command)
            .args(args)
            .current_dir(worktree_path)
            .output()?;
        Ok(output)
    }

    /// 统计 Worktree 中的 diff 变化（行数）
    pub fn count_diff_lines(worktree_path: &PathBuf) -> Result<usize> {
        let output = Command::new("git")
            .args(["diff", "--stat"])
            .current_dir(worktree_path)
            .output()?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        // 解析 `1 file changed, 5 insertions(+), 3 deletions(-)` 中的数字和
        let mut total = 0usize;
        for word in stdout.split_whitespace() {
            if let Ok(n) = word.trim_matches(|c: char| !c.is_ascii_digit()).parse::<usize>() {
                total += n;
            }
        }
        Ok(total)
    }

    /// 提交 Worktree 中的变更
    pub fn commit_worktree(worktree_path: &PathBuf, message: &str) -> Result<Option<String>> {
        let _ = Command::new("git")
            .args(["add", "-A"])
            .current_dir(worktree_path)
            .status()?;

        let output = Command::new("git")
            .args(["commit", "-m", message])
            .current_dir(worktree_path)
            .output()?;

        if output.status.success() {
            // 获取 commit hash
            let hash_output = Command::new("git")
                .args(["rev-parse", "HEAD"])
                .current_dir(worktree_path)
                .output()?;
            let hash = String::from_utf8_lossy(&hash_output.stdout).trim().to_string();
            Ok(Some(hash))
        } else {
            // 无变更，无需 commit
            Ok(None)
        }
    }

    /// 将 Worktree 的变更 cherry-pick 回主仓库
    pub fn merge_worktree(worktree_path: &PathBuf, main_repo: &PathBuf) -> Result<()> {
        let hash_output = Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(worktree_path)
            .output()?;
        let hash = String::from_utf8_lossy(&hash_output.stdout).trim().to_string();

        if !hash.is_empty() && hash.len() == 40 {
            info!("  Cherry-picking {} into main", &hash[..8]);
            let status = Command::new("git")
                .args(["cherry-pick", &hash])
                .current_dir(main_repo)
                .status()?;

            if !status.success() {
                // Abort on conflict
                let _ = Command::new("git")
                    .args(["cherry-pick", "--abort"])
                    .current_dir(main_repo)
                    .status();
                anyhow::bail!("cherry-pick failed (conflict)");
            }
        }

        Ok(())
    }

    /// 清理单个 Worktree
    pub fn cleanup_worktree(&self, worker_id: &str) -> Result<()> {
        let worktree_path = self.config.workers_dir.join(worker_id);
        let branch = format!("{}/{}", self.config.prefix, worker_id);

        let _ = Command::new("git")
            .args(["worktree", "remove", "--force"])
            .arg(&worktree_path)
            .current_dir(&self.config.main_repo)
            .status();

        let _ = Command::new("git")
            .args(["branch", "-D"])
            .arg(&branch)
            .current_dir(&self.config.main_repo)
            .status();

        info!("  Cleaned worktree: {}", worker_id);
        Ok(())
    }

    /// 清理所有 Worktree
    pub fn cleanup_all(&self) {
        let prefix = &self.config.prefix;
        if let Ok(entries) = std::fs::read_dir(&self.config.workers_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with(prefix) {
                    let _ = self.cleanup_worktree(&name);
                }
            }
        }
    }

    /// 获取 CPU 核心数（简单版，不需要额外依赖）
    pub fn get_cpu_count() -> usize {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
    }
}

/// diff_rank — 结果决胜规则
///
/// 指标相同时，优先选择 diff 体积更小的变更
pub fn diff_rank(score_a: f64, diff_a: usize, score_b: f64, diff_b: usize, lower_is_better: bool) -> std::cmp::Ordering {
    let a_better = if lower_is_better {
        score_a < score_b
    } else {
        score_a > score_b
    };
    let b_better = if lower_is_better {
        score_b < score_a
    } else {
        score_b > score_a
    };

    if a_better {
        std::cmp::Ordering::Less
    } else if b_better {
        std::cmp::Ordering::Greater
    } else {
        // 指标相同 → diff 越小越优
        diff_a.cmp(&diff_b)
    }
}

/// 从 Worker 结果中选最优
pub fn select_best_worker(
    results: &[WorkerResult],
    lower_is_better: bool,
) -> Option<&WorkerResult> {
    results
        .iter()
        .filter(|r| r.status == WorkerStatus::Success && r.guard_passed)
        .min_by(|a, b| {
            diff_rank(a.score, a.diff_size, b.score, b.diff_size, lower_is_better)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_diff_rank_lower_is_better() {
        // score lower=better: a(1.0) better than b(2.0)
        assert_eq!(
            diff_rank(1.0, 100, 2.0, 50, true),
            std::cmp::Ordering::Less
        );
    }

    #[test]
    fn test_diff_rank_same_score_pick_smaller_diff() {
        // same score → smaller diff wins
        assert_eq!(
            diff_rank(5.0, 10, 5.0, 100, true),
            std::cmp::Ordering::Less
        );
    }

    #[test]
    fn test_diff_rank_higher_is_better() {
        // score higher=better: a(90) better than b(80)
        assert_eq!(
            diff_rank(90.0, 50, 80.0, 10, false),
            std::cmp::Ordering::Less
        );
    }

    #[test]
    fn test_select_best() {
        let results = vec![
            WorkerResult {
                worker_id: "a".into(),
                hypothesis: "h1".into(),
                score: 3.0,
                diff_size: 100,
                commit_hash: None,
                guard_passed: true,
                details: String::new(),
                status: WorkerStatus::Success,
            },
            WorkerResult {
                worker_id: "b".into(),
                hypothesis: "h2".into(),
                score: 1.0, // best score
                diff_size: 50,
                commit_hash: None,
                guard_passed: true,
                details: String::new(),
                status: WorkerStatus::Success,
            },
            WorkerResult {
                worker_id: "c".into(),
                hypothesis: "h3".into(),
                score: 2.0,
                diff_size: 10,
                commit_hash: None,
                guard_passed: false, // guard failed → excluded
                details: String::new(),
                status: WorkerStatus::Success,
            },
        ];

        let best = select_best_worker(&results, true).unwrap();
        assert_eq!(best.worker_id, "b");
    }

    #[test]
    fn test_compute_max_workers() {
        let w = WorktreeManager::compute_max_workers(5);
        // max = min(5, cpu_cores/2, 3) ≥ 1
        assert!(w >= 1 && w <= 3);
    }
}

// ============ num_cpus 简单实现（避免额外依赖）============

mod num_cpus {
    pub fn get() -> usize {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
    }
}
