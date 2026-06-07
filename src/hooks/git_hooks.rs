//! Git hooks - Git操作前后处理

use crate::hooks::{HookHandler, HookEvent};
use anyhow::Result;

// Git Pre-Commit Hook
pub struct GitPreCommitHook;

#[async_trait::async_trait]
impl HookHandler for GitPreCommitHook {
    async fn handle(&self, event: &HookEvent) -> Result<()> {
        if let HookEvent::GitPreCommit = event {
            tracing::info!("Running pre-commit checks...");
            // Run cargo check on changed files
            let output = std::process::Command::new("cargo")
                .args(["check", "--quiet"])
                .output()?;
            if !output.status.success() {
                anyhow::bail!("cargo check failed — commit aborted");
            }
            // Run cargo fmt check
            let fmt = std::process::Command::new("cargo")
                .args(["fmt", "--all", "--", "--check"])
                .output()?;
            if !fmt.status.success() {
                anyhow::bail!("cargo fmt check failed — run 'cargo fmt' first");
            }
            tracing::info!("Pre-commit checks passed");
        }
        Ok(())
    }

    fn name(&self) -> &str {
        "git_pre_commit"
    }

    fn priority(&self) -> u32 {
        1
    }
}

// Git Post-Commit Hook
pub struct GitPostCommitHook;

#[async_trait::async_trait]
impl HookHandler for GitPostCommitHook {
    async fn handle(&self, event: &HookEvent) -> Result<()> {
        if let HookEvent::GitPostCommit = event {
            tracing::debug!("Git post-commit hook");
            // TODO: Update indexes, notify services
        }
        Ok(())
    }

    fn name(&self) -> &str {
        "git_post_commit"
    }

    fn priority(&self) -> u32 {
        100
    }
}

// Git Pre-Push Hook
pub struct GitPrePushHook;

#[async_trait::async_trait]
impl HookHandler for GitPrePushHook {
    async fn handle(&self, event: &HookEvent) -> Result<()> {
        if let HookEvent::GitPrePush = event {
            tracing::debug!("Git pre-push hook");
            // TODO: Run full test suite, security checks
        }
        Ok(())
    }

    fn name(&self) -> &str {
        "git_pre_push"
    }

    fn priority(&self) -> u32 {
        1
    }
}

// Git Post-Push Hook
pub struct GitPostPushHook;

#[async_trait::async_trait]
impl HookHandler for GitPostPushHook {
    async fn handle(&self, event: &HookEvent) -> Result<()> {
        if let HookEvent::GitPostPush = event {
            tracing::debug!("Git post-push hook");
            // TODO: Update deployment status, notify team
        }
        Ok(())
    }

    fn name(&self) -> &str {
        "git_post_push"
    }

    fn priority(&self) -> u32 {
        100
    }
}
