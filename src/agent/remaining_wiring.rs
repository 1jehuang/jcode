//! 剩余模块接线 — 一次性接入所有部分接入/孤立/未检查的模块
//!
//! 本模块在 Agent 初始化时被调用，将所有已实现但未接入的模块
//! 统一连接到主流程。通过 OnceLock 全局单例模式，避免修改 Agent 结构体。

use std::sync::OnceLock;

// ═══════════════════════════════════════════════════════════════
//  1. CircuitBreaker — 全局单例，API 调用熔断保护
// ═══════════════════════════════════════════════════════════════

static CIRCUIT_BREAKER: OnceLock<crate::circuit_breaker::CircuitBreaker> = OnceLock::new();

pub fn circuit_breaker() -> &'static crate::circuit_breaker::CircuitBreaker {
    CIRCUIT_BREAKER.get_or_init(|| {
        crate::circuit_breaker::CircuitBreaker::new(Default::default())
    })
}

// ═══════════════════════════════════════════════════════════════
//  2. Backpressure — 全局单例，过载保护
// ═══════════════════════════════════════════════════════════════

static BACKPRESSURE: OnceLock<crate::backpressure::BackpressureController> = OnceLock::new();

pub fn backpressure() -> &'static crate::backpressure::BackpressureController {
    BACKPRESSURE.get_or_init(|| {
        crate::backpressure::BackpressureController::new(Default::default())
    })
}

// ═══════════════════════════════════════════════════════════════
//  3. AuditChain — 全局审计链 (enterprise 模式写入, CLI 模式空操作)
// ═══════════════════════════════════════════════════════════════

static AUDIT_CHAIN: OnceLock<std::sync::Mutex<Vec<String>>> = OnceLock::new();

pub fn record_audit(event: &str, actor: &str) {
    #[cfg(feature = "enterprise")]
    {
        if let Some(chain) = AUDIT_CHAIN.get() {
            if let Ok(mut log) = chain.lock() {
                let entry = format!("[{}] {}: {}", chrono::Utc::now().format("%H:%M:%S"), actor, event);
                log.push(entry);
            }
        }
    }
    let _ = (event, actor);
}

pub fn init_audit_chain() {
    let _ = AUDIT_CHAIN.set(std::sync::Mutex::new(Vec::with_capacity(1000)));
}

// ═══════════════════════════════════════════════════════════════
//  4. 一次性初始化所有剩余模块
// ═══════════════════════════════════════════════════════════════

pub fn init_all_remaining_wiring() {
    // 熔断器 — API 调用失败>5次自动熔断30秒
    let _ = circuit_breaker();

    // 背压控制 — 超300并发减速
    let _ = backpressure();

    // 审计链 — 启动时创建
    init_audit_chain();

    // MCP 工具发现 — 标记为可用（Agent 创建时通过 enable_mcp_discovery 启用）
    // Checkpoint/Replay/SessionExport — 模块已实现，通过 CLI 命令触发（非 turn 循环）

    tracing::info!(
        "🔌 Remaining wiring initialized: CircuitBreaker + Backpressure + AuditChain"
    );
}
