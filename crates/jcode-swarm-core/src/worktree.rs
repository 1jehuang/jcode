//! Git-worktree isolation helpers for parallel swarm workers.
//!
//! When parallel agents explore competing hypotheses (e.g. comparing model
//! architectures or editing multiple sections simultaneously), running each
//! worker in its own linked git worktree prevents file collisions while
//! keeping commits easily reviewable and mergeable back into the main tree.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Workspace isolation strategy for a spawned swarm worker.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case", tag = "mode")]
pub enum WorktreeIsolation {
    /// Share the coordinator's working directory (current default).
    #[default]
    Inherit,
    /// Allocate a dedicated linked git worktree on a scoped branch.
    Worktree {
        /// Optional branch prefix (defaults to `jcode-swarm`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch_prefix: Option<String>,
    },
}

/// Resolved, validated filesystem and branch coordinates for one worker worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeSpec {
    pub repo_root: PathBuf,
    pub worktree_path: PathBuf,
    pub branch_name: String,
}

fn sanitize_segment(raw: &str) -> Result<String, String> {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let collapsed = cleaned.trim_matches('-').to_string();
    if collapsed.is_empty() || collapsed == "." || collapsed == ".." {
        return Err(format!("invalid worktree identifier segment: `{raw}`"));
    }
    Ok(collapsed)
}

impl WorktreeSpec {
    /// Build a deterministic, path-traversal-safe worktree spec under
    /// `<repo_root>/.jcode-worktrees/<swarm_id>/<member_name>`.
    pub fn for_member(
        repo_root: impl AsRef<Path>,
        swarm_id: &str,
        member_name: &str,
        branch_prefix: Option<&str>,
    ) -> Result<Self, String> {
        let root = repo_root.as_ref().to_path_buf();
        let swarm_seg = sanitize_segment(swarm_id)?;
        let member_seg = sanitize_segment(member_name)?;
        let prefix_seg = match branch_prefix {
            Some(p) if !p.trim().is_empty() => sanitize_segment(p)?,
            _ => "jcode-swarm".to_string(),
        };

        let worktree_path = root
            .join(".jcode-worktrees")
            .join(&swarm_seg)
            .join(&member_seg);
        let branch_name = format!("{prefix_seg}/{swarm_seg}/{member_seg}");

        Ok(Self {
            repo_root: root,
            worktree_path,
            branch_name,
        })
    }

    /// Create the linked git worktree at `self.worktree_path` on a new branch
    /// rooted at `HEAD`.
    pub fn create(&self) -> Result<PathBuf, String> {
        if let Some(parent) = self.worktree_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed to prepare worktree parent dir: {e}"))?;
        }
        let out = Command::new("git")
            .current_dir(&self.repo_root)
            .args(["worktree", "add", "-b", &self.branch_name])
            .arg(&self.worktree_path)
            .arg("HEAD")
            .output()
            .map_err(|e| format!("failed to invoke git worktree add: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "git worktree add failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(self.worktree_path.clone())
    }

    /// Remove the linked git worktree and optionally delete its temporary branch.
    pub fn remove(&self, delete_branch: bool) -> Result<(), String> {
        let out = Command::new("git")
            .current_dir(&self.repo_root)
            .args(["worktree", "remove", "--force"])
            .arg(&self.worktree_path)
            .output()
            .map_err(|e| format!("failed to invoke git worktree remove: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "git worktree remove failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        if delete_branch {
            let b = Command::new("git")
                .current_dir(&self.repo_root)
                .args(["branch", "-D", &self.branch_name])
                .output()
                .map_err(|e| format!("failed to delete worktree branch: {e}"))?;
            if !b.status.success() {
                return Err(format!(
                    "git branch -D failed: {}",
                    String::from_utf8_lossy(&b.stderr).trim()
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn spec_sanitizes_segments_and_rejects_empty() {
        let spec = WorktreeSpec::for_member("/tmp/repo", "Swarm 1", "../Worker A", None)
            .expect("valid sanitized spec");
        assert_eq!(spec.branch_name, "jcode-swarm/swarm-1/worker-a");
        assert!(
            spec.worktree_path
                .ends_with(".jcode-worktrees/swarm-1/worker-a")
        );
        assert!(WorktreeSpec::for_member("/tmp/repo", "///", "worker", None).is_err());
    }

    #[test]
    fn parallel_workers_edit_isolated_git_worktrees_without_collision() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let repo = std::env::temp_dir().join(format!("jcode-wt-test-{nonce}"));
        std::fs::create_dir_all(&repo).unwrap();

        let run_git = |dir: &Path, args: &[&str]| {
            let out = Command::new("git")
                .current_dir(dir)
                .args([
                    "-c",
                    "user.name=Swarm Test",
                    "-c",
                    "user.email=swarm-test@example.invalid",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .expect("run git");
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        };

        run_git(&repo, &["init", "-b", "main"]);
        std::fs::write(repo.join("model.txt"), "baseline\n").unwrap();
        run_git(&repo, &["add", "model.txt"]);
        run_git(&repo, &["commit", "-m", "initial"]);

        let spec_a = WorktreeSpec::for_member(&repo, "exp-01", "worker-a", None).unwrap();
        let spec_b = WorktreeSpec::for_member(&repo, "exp-01", "worker-b", None).unwrap();
        let wt_a = spec_a.create().expect("create worktree A");
        let wt_b = spec_b.create().expect("create worktree B");

        // Each worker writes a conflicting variant to the same filename with zero collision.
        std::fs::write(wt_a.join("model.txt"), "variant-A\n").unwrap();
        std::fs::write(wt_b.join("model.txt"), "variant-B\n").unwrap();

        assert_eq!(
            std::fs::read_to_string(repo.join("model.txt")).unwrap(),
            "baseline\n"
        );
        assert_eq!(
            std::fs::read_to_string(wt_a.join("model.txt")).unwrap(),
            "variant-A\n"
        );
        assert_eq!(
            std::fs::read_to_string(wt_b.join("model.txt")).unwrap(),
            "variant-B\n"
        );

        spec_a.remove(true).expect("cleanup worktree A");
        spec_b.remove(true).expect("cleanup worktree B");
        assert!(!wt_a.exists());
        assert!(!wt_b.exists());
        let _ = std::fs::remove_dir_all(&repo);
    }
}
