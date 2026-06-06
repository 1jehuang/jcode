//! Telemetry module — 双模式遥测桥接
//!
//! **CLI 模式** (default features): 所有函数为空操作，零开销
//! **Server 模式** (--features server): 桥接到 carpai_telemetry
//!
//! carpai_telemetry 能力 (7 模块):
//!   - tracer:       Span层次 (Interaction→LLM Request→Tool Execution)
//!   - cost_tracker: Token成本追踪+预算告警 (默认 $5/会话)
//!   - metrics:      MetricsCollector (Counter/Histogram/Gauge)
//!   - resource_monitor: CPU/Memory/Heap 监控
//!   - health_check: 系统自检+Provider连通性
//!   - slow_operation_detector: >10s 慢操作标记
//!   - commit_attribution: 代码提交归因
//!
//! 桥接策略：Server 模式下为关键函数启用 true 遥测，
//! CLI 模式保持零开销。

use std::sync::OnceLock;

/// Session end reason enum
#[derive(Debug, Clone, Copy)]
pub enum SessionEndReason {
    NormalExit,
    Unknown,
}

// ═══════════════════════════════════════════════════════════════
//  Server 模式: carpai_telemetry 桥接
// ═══════════════════════════════════════════════════════════════

#[cfg(feature = "server")]
static COST_TRACKER: OnceLock<carpai_telemetry::CostTracker> = OnceLock::new();

#[cfg(feature = "server")]
fn cost_tracker() -> &'static carpai_telemetry::CostTracker {
    COST_TRACKER.get_or_init(|| carpai_telemetry::CostTracker::default())
}

#[cfg(feature = "server")]
static TRACER: std::sync::Mutex<Option<carpai_telemetry::TelemetryTracer>> =
    std::sync::Mutex::new(None);

// ═══════════════════════════════════════════════════════════════
//  Session lifecycle
// ═══════════════════════════════════════════════════════════════

pub fn begin_session_with_parent(
    _provider_name: &str,
    _model: &str,
    _parent_id: Option<String>,
    _is_attach: bool,
) {
    #[cfg(feature = "server")]
    {
        tracing::info!(provider = _provider_name, model = _model, "Telemetry: session begin");
    }
    let _ = (_provider_name, _model, _parent_id, _is_attach);
    #[cfg(feature = "server")]
    {
        if let Ok(mut t) = TRACER.lock() {
            // Note: old tracer code removed as it relied on parent_id: &str
        }
    }
}
            t.replace(carpai_telemetry::TelemetryTracer::new());
            t.as_ref().unwrap().start_interaction(parent_id);
        }
        tracing::info!(parent_id, "Telemetry: session begin");
    }
    let _ = parent_id;
}

pub fn end_session_with_reason(reason: SessionEndReason) {
    #[cfg(feature = "server")]
    {
        if let Ok(mut t) = TRACER.lock() {
            if let Some(tracer) = t.take() {
                let elapsed = tracer.end_interaction();
                let snap = cost_tracker().snapshot();
                tracing::info!(
                    reason = ?reason,
                    session_ms = elapsed,
                    cost_usd = %format!("{:.6}", snap.cost_usd),
                    total_tokens = snap.total_tokens,
                    "Telemetry: session end"
                );
            }
        }
    }
    let _ = reason;
}

pub fn record_crash(reason: SessionEndReason) {
    #[cfg(feature = "server")]
    {
        let snap = cost_tracker().snapshot();
        tracing::error!(
            reason = ?reason,
            cost_usd = %format!("{:.6}", snap.cost_usd),
            "Telemetry: crash recorded"
        );
    }
    let _ = reason;
}

// ═══════════════════════════════════════════════════════════════
//  Turn lifecycle
// ═══════════════════════════════════════════════════════════════

pub fn record_turn() {
    #[cfg(feature = "server")]
    {
        let snap = cost_tracker().snapshot();
        tracing::debug!(tokens = snap.total_tokens, cost = %format!("{:.6}", snap.cost_usd), "Telemetry: turn");
    }
}

pub fn record_assistant_response() {
    #[cfg(feature = "server")]
    {
        tracing::debug!("Telemetry: assistant response");
    }
}

pub fn record_user_cancelled() {
    #[cfg(feature = "server")]
    {
        tracing::info!("Telemetry: user cancelled");
    }
}

pub fn record_auto_continue_completed(duration_ms: u64) {
    #[cfg(feature = "server")]
    {
        tracing::debug!(duration_ms, "Telemetry: auto-continue completed");
    }
    let _ = duration_ms;
}

// ═══════════════════════════════════════════════════════════════
//  Token usage → carpai_telemetry::CostTracker
// ═══════════════════════════════════════════════════════════════

pub fn record_token_usage(
    input: u64,
    output: u64,
    cache_read: Option<u64>,
    cache_creation: Option<u64>,
) {
    #[cfg(feature = "server")]
    {
        cost_tracker().record(input, output, cache_read, cache_creation);
    }
    let _ = (input, output, cache_read, cache_creation);
}

// ═══════════════════════════════════════════════════════════════
//  Tool execution → carpai_telemetry::tracer Span
// ═══════════════════════════════════════════════════════════════

pub fn record_tool_call() {
    #[cfg(feature = "server")]
    {
        let span = carpai_telemetry::Span::root("ToolCall")
            .with_kind(carpai_telemetry::SpanKind::ToolExecution);
        let elapsed = span.end_and_log();
        tracing::debug!(elapsed_ms = elapsed, "Telemetry: tool call");
    }
}

pub fn record_tool_failure() {
    #[cfg(feature = "server")]
    {
        let span = carpai_telemetry::Span::root("ToolFailure")
            .with_kind(carpai_telemetry::SpanKind::ToolExecution)
            .with_attr("status", "failure");
        let elapsed = span.end_and_log();
        tracing::warn!(elapsed_ms = elapsed, "Telemetry: tool failure");
    }
}

pub fn record_tool_execution(name: &str, input: &str, success: bool, latency_ms: u64) {
    #[cfg(feature = "server")]
    {
        let span = carpai_telemetry::Span::root(name)
            .with_kind(carpai_telemetry::SpanKind::ToolExecution)
            .with_attr("success", &success.to_string())
            .with_attr("latency_ms", &latency_ms.to_string());
        let elapsed = span.end_and_log();
        tracing::info!(
            tool = name,
            success,
            latency_ms,
            span_elapsed_ms = elapsed,
            "Telemetry: tool executed"
        );
    }
    let _ = (name, input, success, latency_ms);
}

// ═══════════════════════════════════════════════════════════════
//  Connection
// ═══════════════════════════════════════════════════════════════

pub fn record_connection_type(connection: &str) {
    #[cfg(feature = "server")]
    {
        tracing::info!(connection, "Telemetry: connection type");
    }
    let _ = connection;
}

// ═══════════════════════════════════════════════════════════════
//  Setup
// ═══════════════════════════════════════════════════════════════

pub fn record_setup_step_once(tag: &str) {
    #[cfg(feature = "server")]
    {
        tracing::debug!(tag, "Telemetry: setup step");
    }
    let _ = tag;
}

// ═══════════════════════════════════════════════════════════════
//  Provider / Auth
// ═══════════════════════════════════════════════════════════════

pub fn record_provider_selected(id: &str) {
    #[cfg(feature = "server")]
    {
        tracing::info!(provider = id, "Telemetry: provider selected");
    }
    let _ = id;
}

pub fn record_auth_started(id: &str, kind: &str) {
    #[cfg(feature = "server")]
    {
        tracing::debug!(provider = id, kind, "Telemetry: auth started");
    }
    let _ = (id, kind);
}

pub fn record_auth_surface_blocked_reason(reason: &str) {
    #[cfg(feature = "server")]
    {
        tracing::warn!(reason, "Telemetry: auth blocked");
    }
    let _ = reason;
}

pub fn record_auth_failed_reason(reason: &str) {
    #[cfg(feature = "server")]
    {
        tracing::warn!(reason, "Telemetry: auth failed");
    }
    let _ = reason;
}

pub fn record_auth_success(provider: &str, method: &str) {
    #[cfg(feature = "server")]
    {
        tracing::info!(provider, method, "Telemetry: auth success");
    }
    let _ = (provider, method);
}

// ═══════════════════════════════════════════════════════════════
//  Memory
// ═══════════════════════════════════════════════════════════════

pub fn record_memory_injected(count: usize, age_ms: u64) {
    #[cfg(feature = "server")]
    {
        tracing::debug!(count, age_ms, "Telemetry: memory injected");
    }
    let _ = (count, age_ms);
}
