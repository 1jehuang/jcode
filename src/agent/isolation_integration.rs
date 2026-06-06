//! AgentIsolationEngine — 接入 Agent 主循环
//!
//! 在每个 Turn 的工具执行前后调用隔离引擎:
//!   Pooled     → 从AgentPool复用实例 (轻量只读查询)
//!   InProcess  → 同进程+缓存继承 (一般任务)
//!   Worktree   → git worktree隔离 (破坏性文件操作)
//!   Sandbox    → Docker容器隔离 (不可信代码执行)
//!   Remote     → GPU感知远程分发 (推理任务)
//!
//! 接入点: execute_tool() 前选择隔离级别, 工具执行后清理

use std::sync::Arc;
use std::path::PathBuf;
use tracing::{debug, info};

use super::Agent;

/// 工具隔离上下文 (在 execute_tool 前创建)
pub struct IsolationContext {
    /// 活跃的 worktree slug (如果使用 worktree 隔离)
    pub active_worktree: Option<String>,
    /// 沙箱结果 (如果使用 sandbox 隔离)
    pub sandbox_result: Option<carpai_tool_core::agent_isolation::SandboxResult>,
}

impl Agent {
    /// 在执行工具前: 根据工具类型选择隔离级别
    ///
    /// 返回 IsolationContext (包含需要清理的资源)
    pub async fn prepare_isolation(
        &self,
        tool_name: &str,
        is_destructive: bool,
        working_dir: Option<&PathBuf>,
    ) -> Option<IsolationContext> {
        let engine = match &self.isolation_engine {
            Some(e) => e,
            None => return None,
        };

        let is_readonly = !is_destructive;
        let estimated_tokens = 5000;

        let level = engine.select_level(is_readonly, estimated_tokens, is_destructive);

        match level {
            carpai_tool_core::agent_isolation::IsolationLevel::Pooled => {
                debug!("[Isolation] Using Pooled agent for tool: {}", tool_name);
                None
            }
            carpai_tool_core::agent_isolation::IsolationLevel::InProcess => {
                debug!("[Isolation] Using InProcess (cache inherited) for tool: {}", tool_name);
                None
            }
            carpai_tool_core::agent_isolation::IsolationLevel::Worktree => {
                if let Some(ref wt_mgr) = engine.worktree_manager {
                    let slug = format!("agent-{}", tool_name.replace('/', "-"));
                    let result = wt_mgr.create(&slug, None).await;
                    if result.success {
                        if let Some(ref wt) = result.worktree {
                            let agent_id = uuid::Uuid::new_v4();
                            wt_mgr.activate(&slug, agent_id, &slug).await;
                            info!("[Isolation] Worktree created for tool {}: {}", tool_name, wt.path.display());
                            return Some(IsolationContext { active_worktree: Some(slug), sandbox_result: None });
                        }
                    }
                }
                None
            }
            carpai_tool_core::agent_isolation::IsolationLevel::Sandbox { ref config } => {
                if config.enabled {
                    let sandbox = carpai_tool_core::agent_isolation::SandboxManager::new(config.clone());
                    let task_id = format!("sb-{}", uuid::Uuid::new_v4());
                    let cmd = vec![tool_name.to_string()];
                    let wd = working_dir.cloned().unwrap_or_else(|| PathBuf::from("."));
                    let result = sandbox.execute(&task_id, &cmd, &wd).await;
                    if result.success {
                        return Some(IsolationContext { active_worktree: None, sandbox_result: Some(result) });
                    }
                }
                None
            }
            carpai_tool_core::agent_isolation::IsolationLevel::Remote { ref dispatcher } => {
                if dispatcher.has_available_nodes().await {
                    let request = carpai_tool_core::agent_isolation::RemoteTaskRequest {
                        task_id: format!("remote-{}", uuid::Uuid::new_v4()),
                        prompt: tool_name.to_string(),
                        allowed_tools: vec![tool_name.to_string()],
                        max_turns: 5, timeout_secs: 300,
                        target_node: None, session_id: Some(self.session.id.clone()),
                        working_dir: working_dir.cloned(),
                        requires_gpu: true, min_gpu_memory_mb: 4096,
                        priority: carpai_tool_core::agent_isolation::TaskPriority::Normal,
                    };
                    let result = dispatcher.dispatch(&request).await;
                    info!("[Isolation] Remote dispatch result for tool {}: success={}", tool_name, result.success);
                    return Some(IsolationContext { active_worktree: None, sandbox_result: None });
                }
                None
            }
        }
    }

    /// 工具执行后: 清理隔离资源
    pub async fn cleanup_isolation(&self, ctx: Option<IsolationContext>) {
        let ctx = match ctx { Some(c) => c, None => return };
        if let Some(slug) = ctx.active_worktree {
            if let Some(ref engine) = self.isolation_engine {
                if let Some(ref wt_mgr) = engine.worktree_manager {
                    let result = wt_mgr.complete(&slug).await;
                    if result.success { debug!("[Isolation] Worktree {} cleaned up", slug); }
                }
            }
        }
    }

    /// 判断工具是否属于破坏性操作
    pub fn is_destructive_tool(tool_name: &str) -> bool {
        matches!(tool_name, "bash" | "shell" | "write" | "edit" | "delete" | "remove" | "rm" | "mv" | "cp" | "chmod" | "chown")
    }
}

impl Agent {
    pub fn init_isolation(&mut self, pool_config: carpai_tool_core::agent_isolation::PooledAgentConfig, cache_config: carpai_tool_core::agent_isolation::CacheInheritanceConfig) {
        let engine = carpai_tool_core::agent_isolation::AgentIsolationEngine::new(pool_config, cache_config);
        self.isolation_engine = Some(engine);
    }
    pub fn enable_worktree_isolation(&mut self, repo_path: impl Into<PathBuf>, config: carpai_tool_core::agent_isolation::WorktreeConfig) {
        if let Some(ref mut engine) = self.isolation_engine {
            *engine = std::mem::replace(engine, carpai_tool_core::agent_isolation::AgentIsolationEngine::new(carpai_tool_core::agent_isolation::PooledAgentConfig::default(), carpai_tool_core::agent_isolation::CacheInheritanceConfig::default())).with_worktree(repo_path, config);
        }
    }
    pub fn enable_remote_isolation(&mut self, config: carpai_tool_core::agent_isolation::RemoteConfig) {
        if let Some(ref mut engine) = self.isolation_engine {
            *engine = std::mem::replace(engine, carpai_tool_core::agent_isolation::AgentIsolationEngine::new(carpai_tool_core::agent_isolation::PooledAgentConfig::default(), carpai_tool_core::agent_isolation::CacheInheritanceConfig::default())).with_remote(config);
        }
    }
}

pub fn create_full_isolation_engine(repo_path: Option<&std::path::Path>) -> carpai_tool_core::agent_isolation::AgentIsolationEngine {
    let engine = carpai_tool_core::agent_isolation::AgentIsolationEngine::new(
        carpai_tool_core::agent_isolation::PooledAgentConfig::default(),
        carpai_tool_core::agent_isolation::CacheInheritanceConfig::default(),
    );
    if let Some(path) = repo_path {
        engine.with_worktree(path, carpai_tool_core::agent_isolation::WorktreeConfig { enabled: true, ..Default::default() })
    } else { engine }
}
