//! # 实验回滚机制
//!
//! P1: 当实验变更导致破坏性结果时，自动回滚到上一个已知良好状态。
//!
//! ## 回滚级别
//! - `Soft`: git checkout <file> (单文件回滚)
//! - `Mid`: git revert <commit> (提交级回滚)
//! - `Hard`: git reset --hard <baseline> (全量回滚)

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

/// 回滚级别
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RollbackLevel {
    Soft,
    Mid,
    Hard,
}

/// 回滚器——记录快照并在需要时恢复
pub struct RollbackEngine {
    work_dir: PathBuf,
    baseline_commit: Option<String>,
    last_good_commit: Option<String>,
}

impl RollbackEngine {
    pub fn new(work_dir: &Path) -> Result<Self> {
        let baseline = get_current_commit(work_dir);
        Ok(Self {
            work_dir: work_dir.to_path_buf(),
            baseline_commit: baseline.ok(),
            last_good_commit: None,
        })
    }

    /// 创建检查点（保存当前 HEAD commit）
    pub fn checkpoint(&mut self) -> Result<String> {
        let hash = get_current_commit(&self.work_dir)
            .context("checkpoint: cannot read HEAD")?;
        self.last_good_commit = Some(hash.clone());
        tracing::info!("Rollback checkpoint: {}", &hash[..8.min(hash.len())]);
        Ok(hash)
    }

    /// 回滚到上一个检查点
    pub fn rollback(&self, level: RollbackLevel) -> Result<()> {
        match level {
            RollbackLevel::Soft => {
                self.rollback_soft()
            }
            RollbackLevel::Mid => {
                self.rollback_mid()
            }
            RollbackLevel::Hard => {
                self.rollback_hard()
            }
        }
    }

    /// 软回滚: git checkout . (丢弃未提交变更)
    fn rollback_soft(&self) -> Result<()> {
        tracing::warn!("Rollback: soft (discarding working tree changes)");
        run_git(&self.work_dir, &["checkout", "."])?;
        Ok(())
    }

    /// 中回滚: git reset --hard <last_good>
    fn rollback_mid(&self) -> Result<()> {
        let target = self.last_good_commit
            .as_deref()
            .or(self.baseline_commit.as_deref())
            .context("rollback_mid: no checkpoint or baseline")?;

        tracing::warn!("Rollback: mid (reset to {})", &target[..8.min(target.len())]);
        run_git(&self.work_dir, &["reset", "--hard", target])?;
        Ok(())
    }

    /// 硬回滚: git reset --hard <baseline>
    fn rollback_hard(&self) -> Result<()> {
        let target = self.baseline_commit
            .as_deref()
            .context("rollback_hard: no baseline")?;

        tracing::warn!("Rollback: hard (full reset to baseline {})", &target[..8.min(target.len())]);
        run_git(&self.work_dir, &["reset", "--hard", target])?;
        run_git(&self.work_dir, &["clean", "-fd"])?;
        Ok(())
    }

    /// 回滚特定文件到 baseline
    pub fn rollback_file(&self, file: &str) -> Result<()> {
        let target = self.baseline_commit
            .as_deref()
            .unwrap_or("HEAD");
        tracing::warn!("Rollback file: {} -> {}", file, &target[..8.min(target.len())]);
        run_git(&self.work_dir, &["checkout", target, "--", file])?;
        Ok(())
    }
}

/// 获取当前 HEAD commit hash
fn get_current_commit(dir: &Path) -> Result<String> {
    let output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(dir)
        .output()
        .context("get_current_commit: git rev-parse failed")?;
    String::from_utf8(output.stdout)
        .map(|s| s.trim().to_string())
        .context("get_current_commit: invalid UTF-8")
}

/// 运行 git 命令
fn run_git(dir: &Path, args: &[&str]) -> Result<()> {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .status()
        .context("git command failed")?;
    if !status.success() {
        anyhow::bail!("git returned non-zero");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rollback_levels() {
        assert_eq!(RollbackLevel::Soft as u8, 0);
        assert_eq!(RollbackLevel::Mid as u8, 1);
        assert_eq!(RollbackLevel::Hard as u8, 2);
    }

    #[test]
    fn test_rollback_engine_creation() {
        let engine = RollbackEngine::new(Path::new("."));
        assert!(engine.is_ok());
    }
}
