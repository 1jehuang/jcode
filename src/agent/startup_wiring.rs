//! Agent 启动时一站式接入所有增强模块
//!
//! 接入清单:
//!   cache_engine — StableContextBuilder (Reasonix 三大支柱)
//!   compaction::enhanced — CompactionEngine 五级压缩
//!   hooks::enhanced — HookRegistry 9类事件
//!   permissions::enhanced — PermissionEngine deny>ask>allow
//!   federation — FederationScheduler 多控制面
//!
//! 调用方式: 在 Agent::new() 或 server startup 中调用

use std::sync::Arc;
use tracing::info;

/// 为 Agent 接入所有增强模块
pub struct AgentWiring {
    pub context_builder: Option<Arc<carpai_tool_core::cache_engine::StableContextBuilder>>,
    pub hook_registry: Option<Arc<crate::hooks::enhanced::HookRegistry>>,
    pub permission_engine: Option<Arc<crate::permissions::enhanced::PermissionEngine>>,
}

impl AgentWiring {
    /// 创建完整 wiring (用于 Agent)
    pub fn for_agent(system_prompt: &str) -> Self {
        // 1. cache_engine — Reasonix 三大支柱缓存
        // Init token optimizers (first call, lazy init)
        crate::token_optimizer_wiring::init_token_optimizers();

        // Init 14 perf patterns — Claude Code + DeepSeek-TUI + Crush unified
        let _perf_suite = crate::perf_registry::init_all_perf_patterns();

        // Init 12 performance metrics — P0×5 + P1×4 + P2×3
        crate::performance_wiring::init_all_metrics();

        let ctx_builder = Arc::new(
            carpai_tool_core::cache_engine::StableContextBuilder::new(system_prompt)
        );
        info!("[Wiring] StableContextBuilder enabled (Reasonix 3 pillars)");

        // 🔥 MultiClientCache: 三客户端共享前缀, >95% 命中率
        let _ = crate::multi_client_cache::shared_multi_cache();
        info!("[Wiring] MultiClientCache enabled (dscarp-lapce + deepseek-carp + carpai-desk)");

        // 🔍 Sirchmunk: embedding-free realtime codebase search
        // Startup is non-blocking — tools register synchronously, MCP spawns in background
        let ws = std::env::var("CARPAI_WORKSPACE").unwrap_or_else(|_| ".".into());
        tokio::task::spawn(async move {
            if let Err(e) = carpai_sirchmunk::init_sirchmunk(&ws).await {
                tracing::warn!("Sirchmunk not available: {} (pip install sirchmunk to enable)", e);
            } else {
                tracing::info!("🔍 Sirchmunk initialized (data_dir={})", ws);
            }
        });

        // 2. hooks::enhanced — 9类事件Hook
        let hook_registry = Arc::new(crate::hooks::enhanced::HookRegistry::new());
        info!("[Wiring] HookRegistry enabled (9 event types)");

        // 3. permissions::enhanced — deny>ask>allow 权限
        let perm_engine = Arc::new(
            crate::permissions::enhanced::PermissionEngine::new(
                crate::permissions::enhanced::PermissionMode::Default,
            )
        );
        info!("[Wiring] PermissionEngine enabled (deny>ask>allow)");

        Self {
            context_builder: Some(ctx_builder),
            hook_registry: Some(hook_registry),
            permission_engine: Some(perm_engine),
        }
    }

    /// 构建稳定上下文 (用于 Agent 的 messages_for_provider)
    pub fn build_stable_context(&self, new_message: &str) -> String {
        match &self.context_builder {
            Some(b) => b.build_context(new_message),
            None => new_message.to_string(),
        }
    }

    /// 检查工具权限
    pub fn check_permission(
        &self,
        tool_name: &str,
        is_destructive: bool,
    ) -> crate::permissions::enhanced::PermissionResult {
        match &self.permission_engine {
            Some(engine) => engine.check_permission(&crate::permissions::enhanced::PermissionRequest {
                tool_name: tool_name.to_string(),
                args: std::collections::HashMap::new(),
                is_destructive,
                paths: vec![],
                command: None,
                is_compound_command: false,
                sub_commands: vec![],
            }),
            None => crate::permissions::enhanced::PermissionResult {
                decision: crate::permissions::enhanced::PermissionDecision::Allow,
                matched_rules: vec![],
                reason: None,
                was_denied: false,
            },
        }
    }
}

/// 初始化联邦调度器 (enterprise 特性)
#[cfg(feature = "enterprise")]
pub fn init_federation() -> Option<carpai_unified_scheduler::federation::FederationScheduler> {
    let config = carpai_unified_scheduler::federation::FederationConfig {
        enabled: true,
        member_id: hostname::get().map(|h| h.to_string_lossy().to_string()).unwrap_or_default(),
        ..Default::default()
    };
    let scheduler = carpai_unified_scheduler::federation::FederationScheduler::new(config);
    info!("[Wiring] FederationScheduler enabled (multi-control-plane)");
    Some(scheduler)
}

#[cfg(not(feature = "enterprise"))]
pub fn init_federation() -> Option<()> { None }
