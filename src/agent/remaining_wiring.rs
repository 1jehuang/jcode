//! 剩余模块接线 — 一次性接入所有部分接入/孤立/未检查的模块
//!
//! 本模块在 Agent 初始化时被调用，将所有已实现但未接入的模块统一连接到主流程。

use std::sync::OnceLock;

// ═══════════════════════════════════════════════════════════════
//  1. CircuitBreaker — API 调用熔断保护 (失败>5次熔断30秒)
// ═══════════════════════════════════════════════════════════════

static CIRCUIT_BREAKER: OnceLock<crate::circuit_breaker::CircuitBreaker> = OnceLock::new();

pub fn circuit_breaker() -> &'static crate::circuit_breaker::CircuitBreaker {
    CIRCUIT_BREAKER.get_or_init(|| crate::circuit_breaker::CircuitBreaker::new(Default::default()))
}

// ═══════════════════════════════════════════════════════════════
//  2. Backpressure — 过载保护 (超300并发自动降速)
// ═══════════════════════════════════════════════════════════════

static BACKPRESSURE: OnceLock<crate::backpressure::BackpressureController> = OnceLock::new();

pub fn backpressure() -> &'static crate::backpressure::BackpressureController {
    BACKPRESSURE.get_or_init(|| crate::backpressure::BackpressureController::new(Default::default()))
}

// ═══════════════════════════════════════════════════════════════
//  3. AuditChain — 审计日志 (enterprise 模式)
// ═══════════════════════════════════════════════════════════════

static AUDIT_CHAIN: OnceLock<std::sync::Mutex<Vec<String>>> = OnceLock::new();

pub fn record_audit(event: &str, actor: &str) {
    #[cfg(feature = "enterprise")]
    { if let Some(chain) = AUDIT_CHAIN.get() { if let Ok(mut log) = chain.lock() { log.push(format!("[{}] {}: {}", chrono::Utc::now().format("%H:%M:%S"), actor, event)); } } }
    let _ = (event, actor);
}

pub fn init_audit_chain() {
    let _ = AUDIT_CHAIN.set(std::sync::Mutex::new(Vec::with_capacity(1000)));
}

// ═══════════════════════════════════════════════════════════════
//  4. Checkpoint — 文件编辑前自动备份 (最多100快照)
// ═══════════════════════════════════════════════════════════════

static CHECKPOINT: OnceLock<crate::checkpoint::CheckpointManager> = OnceLock::new();

pub fn checkpoint() -> &'static crate::checkpoint::CheckpointManager {
    CHECKPOINT.get_or_init(|| crate::checkpoint::CheckpointManager::new("global", true))
}

pub fn track_file_edit(path: &str) {
    checkpoint().track_edit(path);
}

// ═══════════════════════════════════════════════════════════════
//  5. MCP Discovery — Agent 创建时自动启用工具发现
// ═══════════════════════════════════════════════════════════════

pub fn enable_mcp_discovery_on_agent(agent: &mut super::Agent) {
    let registry = std::sync::Arc::new(crate::mcp::DynamicToolRegistry::new(
        crate::mcp::DynamicRegistryConfig::default(),
    ));
    let config = crate::mcp::DiscoveryConfig::default();
    agent.enable_mcp_discovery(registry, config);
}

// ═══════════════════════════════════════════════════════════════
//  6. DebugPanel — 全局调试面板管理器 (TUI overlay binding)
// ═══════════════════════════════════════════════════════════════

static DEBUG_PANEL: OnceLock<crate::debug_panel::DebugPanelManager> = OnceLock::new();

pub fn debug_panel() -> &'static crate::debug_panel::DebugPanelManager {
    DEBUG_PANEL.get_or_init(crate::debug_panel::DebugPanelManager::new)
}

// ═══════════════════════════════════════════════════════════════
//  统一初始化
// ═══════════════════════════════════════════════════════════════

pub fn init_all_remaining_wiring() {
    let _ = circuit_breaker();
    let _ = backpressure();
    init_audit_chain();
    let _ = checkpoint();
    let _ = debug_panel();
    tracing::info!("🔌 Remaining wiring: CircuitBreaker + Backpressure + AuditChain + Checkpoint + DebugPanel");
}
