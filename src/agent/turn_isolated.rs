//! Turn 隔离包装 — 在每次 turn 执行前后注入隔离引擎
//!
//! 接入点: Agent::run_turn() / run_turn_with_strategy()
//! 调用位置: 在 turn 开始前调用 prepare_turn_isolation()
//!          在 turn 结束后调用 cleanup_turn_isolation()

use super::Agent;
use std::path::PathBuf;

impl Agent {
    /// 在 turn 执行前准备隔离上下文
    /// 
    /// 根据当前 session 上下文自动选择隔离级别:
    /// - 如果是头 turn (首次用户消息) → Pooled/Cache 准备
    /// - 如果检测到破坏性工具 → Worktree/Sandbox 准备
    /// - 如果有 GPU 需求 → Remote 准备
    pub async fn prepare_turn_isolation(&self) -> Option<super::isolation_integration::IsolationContext> {
        let engine = match &self.isolation_engine {
            Some(e) => e,
            None => return None,
        };

        // 从 session 推断任务特征
        let has_destructive = self.session.provider_messages().iter()
            .any(|m| m.content.iter().any(|b| matches!(b, crate::message::ContentBlock::ToolUse { name, .. }
                if Agent::is_destructive_tool(name))));

        let is_readonly = !has_destructive;
        let estimated_tokens = self.session.provider_messages().len() * 1000; // 粗略估算

        let working_dir = self.working_dir().map(PathBuf::from);
        self.prepare_isolation("turn_start", has_destructive, working_dir.as_ref()).await
    }

    /// Turn 结束后清理隔离资源
    pub async fn cleanup_turn_isolation(&self, ctx: Option<super::isolation_integration::IsolationContext>) {
        self.cleanup_isolation(ctx).await;
    }

    /// 全链路隔离 Turn — 包装 run_turn_with_strategy()
    /// 
    /// 使用方式 (替换原有 run_turn 调用):
    /// ```ignore
    /// // before
    /// let result = agent.run_turn(print_output).await?;
    /// // after
    /// let result = agent.run_turn_isolated(print_output).await?;
    /// ```
    pub async fn run_turn_isolated(&mut self, print_output: bool) -> anyhow::Result<String> {
        let iso_ctx = self.prepare_turn_isolation().await;
        let result = self.run_turn(print_output).await;
        self.cleanup_turn_isolation(iso_ctx).await;
        result
    }
}
