//! Git Worktree 管理模块
//!
//! 提供 git worktree 的创建、删除、列出和管理功能，
//! 用于 Swarm 多智能体的工作树隔离。
//!
//! # 对比 git branch 方案
//!
//! git worktree 允许同时检出多个分支到不同目录，
//! 每个 worktree 可以独立修改和构建，互不干扰。
//! 相比 git branch（需要 stash/切换），worktree 更适
//! 合多 Agent 并行工作。

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Git Worktree 信息
#[derive(Debug, Clone)]
pub struct GitWorktree {
    /// Worktree 路径（绝对路径）
    pub path: PathBuf,
    /// 检出的分支名
    pub branch: String,
    /// 当前 HEAD 的 commit hash
    pub head: String,
    /// 是否为当前活动的 worktree
    pub is_active: bool,
    /// 是否为 bare repository（裸仓库）
    pub is_bare: bool,
    /// 是否为 detached HEAD（分离头指针）
    pub is_detached: bool,
}

/// Git Worktree 管理器
pub struct GitWorktreeManager {
    repo_path: PathBuf,
}

impl GitWorktreeManager {
    /// 创建一个新的 Worktree 管理器
    ///
    /// `repo_path` 是 git 仓库的根目录（包含 `.git` 的目录）。
    pub fn new(repo_path: impl Into<PathBuf>) -> Self {
        Self {
            repo_path: repo_path.into(),
        }
    }

    /// 列出所有 worktree
    pub fn list(&self) -> Result<Vec<GitWorktree>> {
        let output = self.git(&["worktree", "list", "--porcelain"])?;
        let mut worktrees = Vec::new();
        let mut current = None;

        for line in output.lines() {
            if line.is_empty() {
                if let Some(wt) = current.take() {
                    worktrees.push(wt);
                }
                continue;
            }

            if let Some(path) = line.strip_prefix("worktree ") {
                let wt = GitWorktree {
                    path: PathBuf::from(path),
                    branch: String::new(),
                    head: String::new(),
                    is_active: false,
                    is_bare: false,
                    is_detached: false,
                };
                current = Some(wt);
            } else if let Some(ref mut wt) = current {
                if let Some(branch) = line.strip_prefix("HEAD ") {
                    wt.head = branch.to_string();
                } else if let Some(branch) = line.strip_prefix("branch refs/heads/") {
                    wt.branch = branch.to_string();
                } else if line == "bare" {
                    wt.is_bare = true;
                } else if line == "detached" {
                    wt.is_detached = true;
                }
            }
        }

        // 第一个列出的 worktree 是当前活动的
        if let Some(first) = worktrees.first_mut() {
            first.is_active = true;
        }

        Ok(worktrees)
    }

    /// 创建一个新的 worktree
    ///
    /// * `path` — worktree 的路径（目录将自动创建）
    /// * `branch` — 要检出的分支名（如果不存在则创建）
    pub fn add(&self, path: impl AsRef<Path>, branch: &str) -> Result<GitWorktree> {
        let path = path.as_ref();
        self.git(&[
            "worktree", "add",
            path.to_str().context("Invalid path")?,
            branch,
        ])?;

        Ok(GitWorktree {
            path: path.to_path_buf(),
            branch: branch.to_string(),
            head: String::new(),
            is_active: false,
            is_bare: false,
            is_detached: false,
        })
    }

    /// 创建一个基于新分支的 worktree
    pub fn add_new_branch(
        &self,
        path: impl AsRef<Path>,
        branch: &str,
        base_branch: &str,
    ) -> Result<GitWorktree> {
        let path = path.as_ref();
        self.git(&[
            "worktree", "add", "-b", branch,
            path.to_str().context("Invalid path")?,
            base_branch,
        ])?;

        Ok(GitWorktree {
            path: path.to_path_buf(),
            branch: branch.to_string(),
            head: String::new(),
            is_active: false,
            is_bare: false,
            is_detached: false,
        })
    }

    /// 删除一个 worktree
    pub fn remove(&self, path: impl AsRef<Path>) -> Result<()> {
        self.git(&[
            "worktree", "remove",
            path.as_ref().to_str().context("Invalid path")?,
        ])?;
        Ok(())
    }

    /// 强制删除一个 worktree（即使有未提交修改）
    pub fn force_remove(&self, path: impl AsRef<Path>) -> Result<()> {
        self.git(&[
            "worktree", "remove", "--force",
            path.as_ref().to_str().context("Invalid path")?,
        ])?;
        Ok(())
    }

    /// 获取 worktree 的数量
    pub fn count(&self) -> Result<usize> {
        Ok(self.list()?.len())
    }

    /// 检查是否有足够数量的 worktree（用于 swarm 调度）
    pub fn has_available_slot(&self, max_worktrees: usize) -> Result<bool> {
        Ok(self.count()? < max_worktrees)
    }

    fn git(&self, args: &[&str]) -> Result<String> {
        let output = Command::new("git")
            .args(args)
            .current_dir(&self.repo_path)
            .output()
            .context("Failed to execute git command")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            anyhow::bail!("git {} failed: {}", args.join(" "), stderr.trim());
        }

        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_new_manager() {
        let tmp = TempDir::new().unwrap();
        Command::new("git")
            .args(["init"])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        Command::new("git")
            .args(["config", "user.email", "test@test.com"])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(tmp.path())
            .output()
            .unwrap();

        let manager = GitWorktreeManager::new(tmp.path());
        let worktrees = manager.list().unwrap();
        assert_eq!(worktrees.len(), 1);
    }
}
