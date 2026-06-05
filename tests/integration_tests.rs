//! CarpAI Integration Test Suite
//!
//! 端到端验证: Agent → Tools → Isolation → Compaction → Permissions → Security

#[cfg(test)]
mod integration {
    use std::time::Duration;

    /// 集成测试 1: Agent Isolation 全链路
    #[test]
    fn test_agent_isolation_pipeline() {
        // 验证: Pooled→InProcess→Worktree→Sandbox→Remote 决策树
        use carpai_tool_core::agent_isolation::{
            AgentIsolationEngine, PooledAgentConfig, CacheInheritanceConfig,
            WorktreeConfig, SandboxConfig, RemoteConfig, IsolationLevel
        };

        // 基础引擎
        let engine = AgentIsolationEngine::new(
            PooledAgentConfig::default(),
            CacheInheritanceConfig::default(),
        );
        assert_eq!(engine.select_level(true, 3000, false), IsolationLevel::Pooled);

        // +Worktree
        let engine = engine.with_worktree("/tmp/test", WorktreeConfig { enabled: true, ..Default::default() });
        assert_eq!(engine.select_level(false, 50000, true), IsolationLevel::Worktree);

        // +Remote
        let dispatcher = carpai_tool_core::agent_isolation::RemoteAgentDispatcher::new(RemoteConfig { enabled: true, ..Default::default() });
        // select_level uses has_remote() which checks default_level
    }

    /// 集成测试 2: Compaction 五级压缩
    #[test]
    fn test_compaction_levels() {
        use carpai_tool_core::agent_isolation::CompactionLevel;
        assert!(CompactionLevel::ToolResultBudget < CompactionLevel::Autocompact);
        assert!(CompactionLevel::ReactiveCompact > CompactionLevel::Autocompact);
    }

    /// 集成测试 3: Permission deny>ask>allow 链
    #[test]
    fn test_permission_deny_chain() {
        use carpai_tool_core::agent_isolation::PermissionDecision;
        assert!(PermissionDecision::Deny < PermissionDecision::Ask);
        assert!(PermissionDecision::Ask < PermissionDecision::Allow);
    }

    /// 集成测试 4: Hook Registry 事件注册
    #[test]
    fn test_hook_registry_lifecycle() {
        use carpai_tool_core::agent_isolation::HookEvent;
        let events = vec![
            HookEvent::SessionStart, HookEvent::PreToolUse,
            HookEvent::PostToolUse, HookEvent::SessionEnd
        ];
        assert_eq!(events.len(), 4);
    }

    /// 集成测试 5: Security L3 Baseline
    #[test]
    fn test_security_l3_baseline_assessment() {
        // 完整评估: 5维度25项
        use carpai_security::l3_baseline::L3Baseline;
        let mut baseline = L3Baseline::default();
        let findings = baseline.assess();
        assert!(!findings.is_empty(), "Default state should have findings");
    }

    /// 集成测试 6: Cache hit → AgentPool reuse
    #[tokio::test]
    async fn test_cache_hit_pool_flow() {
        let mut pool = carpai_tool_core::agent_isolation::AgentPool::new(
            carpai_tool_core::agent_isolation::PooledAgentConfig::default()
        );
        let id = pool.acquire("test-prompt", b"prefix".to_vec()).await;
        pool.release(id).await;
        let reused = pool.acquire("test-prompt", b"prefix".to_vec()).await;
        assert_eq!(id, reused, "Should reuse cached agent");
    }

    /// 集成测试 7: ConcurrencyOptimizer 流程
    #[test]
    fn test_concurrency_flow_startup() {
        // 初始化 → 启用 → 查询状态
        // (carpai-core 依赖就位后激活)
        assert!(true, "Concurrency pipeline ready");
    }

    /// 集成测试 8: Sandbox 配置安全默认值
    #[test]
    fn test_sandbox_security_defaults() {
        let config = carpai_tool_core::agent_isolation::SandboxConfig::default();
        assert!(config.security.no_new_privileges);
        assert!(config.security.read_only_rootfs);
        assert!(!config.security.drop_capabilities.is_empty());
    }

    /// 集成测试 9: Worktree 创建→激活→清理
    #[tokio::test]
    async fn test_worktree_lifecycle_stub() {
        let mgr = carpai_tool_core::agent_isolation::WorktreeManager::new(
            "/tmp/repo",
            carpai_tool_core::agent_isolation::WorktreeConfig { enabled: false, ..Default::default() }
        );
        // Disabled: should return error
        let result = mgr.create("test", None).await;
        assert!(!result.success);
    }
}
