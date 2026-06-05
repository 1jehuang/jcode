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
    pub sandbox_result: Option<crate::carpai_tool_core::agent_isolation::SandboxResult>,
}

impl Agent {
    /// 在执行工具前: 根据工具类型选择隔离级别
    ///
    /// 返回 IsolationContext (包含需要清理的资源)
    ///
    /// 使用示例:
    /// ```ignore
    /// let ctx = agent.prepare_isolation(&tool_name, &tool_input).await?;
    /// // ... 执行工具 ...
    /// agent.cleanup_isolation(ctx).await;
    /// ```
    pub async fn prepare_isolation(
        &self,
        tool_name: &str,
        is_destructive: bool,
        working_dir: Option<&PathBuf>,
    ) -> Option<IsolationContext> {
        // 检查是否启用隔离
        let engine = match &self.isolation_engine {
            Some(e) => e,
            None => return None,
        };

        let is_readonly = !is_destructive;
        let estimated_tokens = 5000; // 可从上下文大小估算

        let level = engine.select_level(is_readonly, estimated_tokens, is_destructive);

        match level {
            crate::carpai_tool_core::agent_isolation::IsolationLevel::Pooled => {
                debug!("[Isolation] Using Pooled agent for tool: {}", tool_name);
                None
            }

            crate::carpai_tool_core::agent_isolation::IsolationLevel::InProcess => {
                debug!("[Isolation] Using InProcess (cache inherited) for tool: {}", tool_name);
                None
            }

            crate::carpai_tool_core::agent_isolation::IsolationLevel::Worktree => {
                if let Some(ref wt_mgr) = engine.worktree_manager {
                    let slug = format!("agent-{}", tool_name.replace('/', "-"));
                    let result = wt_mgr.create(&slug, None).await;
                    if result.success {
                        if let Some(ref wt) = result.worktree {
                            let agent_id = uuid::Uuid::new_v4();
                            wt_mgr.activate(&slug, agent_id, &slug).await;
                            info!("[Isolation] Worktree created for tool {}: {}", tool_name, wt.path.display());
                            return Some(IsolationContext {
                                active_worktree: Some(slug),
                                sandbox_result: None,
                            });
                        }
                    }
                }
                debug!("[Isolation] Worktree unavailable, falling back for tool: {}", tool_name);
                None
            }

            crate::carpai_tool_core::agent_isolation::IsolationLevel::Sandbox { ref config } => {
                if config.enabled {
                    let sandbox = crate::carpai_tool_core::agent_isolation::SandboxManager::new(config.clone());
                    let task_id = format!("sb-{}", uuid::Uuid::new_v4());
                    let cmd = vec![tool_name.to_string()];
                    let wd = working_dir.cloned().unwrap_or_else(|| PathBuf::from("."));

                    let result = sandbox.execute(&task_id, &cmd, &wd).await;
                    info!("[Isolation] Sandbox result for tool {}: success={}", tool_name, result.success);

                    if result.success {
                        return Some(IsolationContext {
                            active_worktree: None,
                            sandbox_result: Some(result),
                        });
                    }
                }
                debug!("[Isolation] Sandbox disabled/unavailable for tool: {}", tool_name);
                None
            }

            crate::carpai_tool_core::agent_isolation::IsolationLevel::Remote { ref dispatcher } => {
                if dispatcher.has_available_nodes().await {
                    let request = crate::carpai_tool_core::agent_isolation::RemoteTaskRequest {
                        task_id: format!("remote-{}", uuid::Uuid::new_v4()),
                        prompt: tool_name.to_string(),
                        allowed_tools: vec![tool_name.to_string()],
                        max_turns: 5,
                        timeout_secs: 300,
                        target_node: None,
                        session_id: Some(self.session.id.clone()),
                        working_dir: working_dir.cloned(),
                        requires_gpu: true,
                        min_gpu_memory_mb: 4096,
                        priority: crate::carpai_tool_core::agent_isolation::TaskPriority::Normal,
                    };
                    let result = dispatcher.dispatch(&request).await;
                    info!("[Isolation] Remote dispatch result for tool {}: success={}", tool_name, result.success);
                    return Some(IsolationContext {
                        active_worktree: None,
                        sandbox_result: None,
                    });
                }
                debug!("[Isolation] No remote nodes available for tool: {}", tool_name);
                None
            }
        }
    }

    /// 工具执行后: 清理隔离资源
    pub async fn cleanup_isolation(&self, ctx: Option<IsolationContext>) {
        let ctx = match ctx {
            Some(c) => c,
            None => return,
        };

        // 清理 worktree
        if let Some(slug) = ctx.active_worktree {
            if let Some(ref engine) = self.isolation_engine {
                if let Some(ref wt_mgr) = engine.worktree_manager {
                    let result = wt_mgr.complete(&slug).await;
                    if result.success {
                        debug!("[Isolation] Worktree {} cleaned up", slug);
                    }
                }
            }
        }
    }

    /// 判断工具是否属于破坏性操作
    pub fn is_destructive_tool(tool_name: &str) -> bool {
        matches!(
            tool_name,
            "bash" | "shell" | "write" | "edit" | "delete" | "remove"
                | "rm" | "mv" | "cp" | "chmod" | "chown"
        )
    }
}

/// Agent 结构体扩展: 持有隔离引擎
impl Agent {
    /// 初始化隔离引擎 (在 Agent 创建时调用)
    pub fn init_isolation(
        &mut self,
        pool_config: crate::carpai_tool_core::agent_isolation::PooledAgentConfig,
        cache_config: crate::carpai_tool_core::agent_isolation::CacheInheritanceConfig,
    ) {
        let engine = crate::carpai_tool_core::agent_isolation::AgentIsolationEngine::new(
            pool_config,
            cache_config,
        );
        self.isolation_engine = Some(engine);
    }

    /// 启用 Worktree 隔离
    pub fn enable_worktree_isolation(
        &mut self,
        repo_path: impl Into<PathBuf>,
        config: crate::carpai_tool_core::agent_isolation::WorktreeConfig,
    ) {
        if let Some(ref mut engine) = self.isolation_engine {
            *engine = std::mem::replace(engine,
                crate::carpai_tool_core::agent_isolation::AgentIsolationEngine::new(
                    crate::carpai_tool_core::agent_isolation::PooledAgentConfig::default(),
                    crate::carpai_tool_core::agent_isolation::CacheInheritanceConfig::default(),
                )
            ).with_worktree(repo_path, config);
        }
    }

    /// 启用 Remote GPU 分发
    pub fn enable_remote_isolation(
        &mut self,
        config: crate::carpai_tool_core::agent_isolation::RemoteConfig,
    ) {
        if let Some(ref mut engine) = self.isolation_engine {
            *engine = std::mem::replace(engine,
                crate::carpai_tool_core::agent_isolation::AgentIsolationEngine::new(
                    crate::carpai_tool_core::agent_isolation::PooledAgentConfig::default(),
                    crate::carpai_tool_core::agent_isolation::CacheInheritanceConfig::default(),
                )
            ).with_remote(config);
        }
    }
}

/// 便捷函数: 为 Agent 创建全功能隔离引擎
pub fn create_full_isolation_engine(
    repo_path: Option<&std::path::Path>,
) -> crate::carpai_tool_core::agent_isolation::AgentIsolationEngine {
    let engine = crate::carpai_tool_core::agent_isolation::AgentIsolationEngine::new(
        crate::carpai_tool_core::agent_isolation::PooledAgentConfig::default(),
        crate::carpai_tool_core::agent_isolation::CacheInheritanceConfig::default(),
    );

    if let Some(path) = repo_path {
        engine.with_worktree(path,
            crate::carpai_tool_core::agent_isolation::WorktreeConfig {
                enabled: true,
                ..Default::default()
            })
    } else {
        engine
    }
}
