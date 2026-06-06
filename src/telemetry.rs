//! Telemetry module — 双模式遥测桥接
//!
//! **CLI 模式** (default features): 所有函数为空操作，零开销
//! **Server 模式** (--features server): 桥接到 carpai_telemetry (OpenTelemetry)
//!
//! carpai_telemetry 能力 (7 模块):
//!   - tracer:       Span层次 (Interaction→LLM Request→Tool Execution)
//!   - metrics:      MetricsCollector (Counter/Histogram/Gauge)
//!   - cost_tracker: Token成本追踪+预算告警
//!   - resource_monitor: CPU/Memory/Heap 监控
//!   - health_check: 系统自检+Provider连通性
//!   - types:        数据类型定义
//!   - commit_attribution: 代码提交归因

/// Session end reason enum
#[derive(Debug, Clone, Copy)]
pub enum SessionEndReason {
    NormalExit,
    Unknown,
}

// ═══════════════════════════════════════════════════════════════
//  Session lifecycle
// ═══════════════════════════════════════════════════════════════

pub fn begin_session_with_parent(_parent_id: &str) {
    #[cfg(feature = "server")]
    {
        tracing::info!(parent_id = _parent_id, "Telemetry: session begin (parent)");
    }
}

pub fn end_session_with_reason(_reason: SessionEndReason) {
    #[cfg(feature = "server")]
    {
        let reason_str = match _reason {
            SessionEndReason::NormalExit => "normal_exit",
            SessionEndReason::Unknown => "unknown",
        };
        tracing::info!(reason = reason_str, "Telemetry: session end");
    }
}

pub fn record_crash(_reason: SessionEndReason) {
    #[cfg(feature = "server")]
    {
        tracing::error!(reason = ?_reason, "Telemetry: crash recorded");
    }
}

// ═══════════════════════════════════════════════════════════════
//  Turn lifecycle
// ═══════════════════════════════════════════════════════════════

pub fn record_turn() {
    #[cfg(feature = "server")]
    {
        tracing::debug!("Telemetry: turn recorded");
    }
}

pub fn record_assistant_response() {
    #[cfg(feature = "server")]
    {
        tracing::debug!("Telemetry: assistant response recorded");
    }
}

pub fn record_user_cancelled() {
    #[cfg(feature = "server")]
    {
        tracing::info!("Telemetry: user cancelled");
    }
}

pub fn record_auto_continue_completed(_duration_ms: u64) {
    #[cfg(feature = "server")]
    {
        tracing::debug!(duration_ms = _duration_ms, "Telemetry: auto-continue completed");
    }
}

// ═══════════════════════════════════════════════════════════════
//  Token usage
// ═══════════════════════════════════════════════════════════════

pub fn record_token_usage(
    input: u64,
    output: u64,
    cache_read: Option<u64>,
    cache_creation: Option<u64>,
) {
    #[cfg(feature = "server")]
    {
        tracing::info!(
            input_tokens = input,
            output_tokens = output,
            cache_read = cache_read,
            cache_creation = cache_creation,
            "Telemetry: token usage recorded"
        );
    }
    let _ = (input, output, cache_read, cache_creation);
}

// ═══════════════════════════════════════════════════════════════
//  Tool execution
// ═══════════════════════════════════════════════════════════════

pub fn record_tool_call() {
    #[cfg(feature = "server")]
    {
        tracing::debug!("Telemetry: tool call");
    }
}

pub fn record_tool_failure() {
    #[cfg(feature = "server")]
    {
        tracing::warn!("Telemetry: tool failure");
    }
}

pub fn record_tool_execution(_name: &str, _input: &str, _success: bool, _latency_ms: u64) {
    #[cfg(feature = "server")]
    {
        tracing::info!(
            tool = _name,
            success = _success,
            latency_ms = _latency_ms,
            "Telemetry: tool executed"
        );
    }
    let _ = (_name, _input, _success, _latency_ms);
}

// ═══════════════════════════════════════════════════════════════
//  Connection
// ═══════════════════════════════════════════════════════════════

pub fn record_connection_type(_connection: &str) {
    #[cfg(feature = "server")]
    {
        tracing::info!(connection = _connection, "Telemetry: connection type");
    }
    let _ = _connection;
}

// ═══════════════════════════════════════════════════════════════
//  Setup
// ═══════════════════════════════════════════════════════════════

pub fn record_setup_step_once(_tag: &str) {
    #[cfg(feature = "server")]
    {
        tracing::debug!(tag = _tag, "Telemetry: setup step");
    }
    let _ = _tag;
}

// ═══════════════════════════════════════════════════════════════
//  Provider / Auth
// ═══════════════════════════════════════════════════════════════

pub fn record_provider_selected(_id: &str) {
    #[cfg(feature = "server")]
    {
        tracing::info!(provider = _id, "Telemetry: provider selected");
    }
    let _ = _id;
}

pub fn record_auth_started(_id: &str, _kind: &str) {
    #[cfg(feature = "server")]
    {
        tracing::debug!(provider = _id, kind = _kind, "Telemetry: auth started");
    }
    let _ = (_id, _kind);
}

pub fn record_auth_surface_blocked_reason(_reason: &str) {
    #[cfg(feature = "server")]
    {
        tracing::warn!(reason = _reason, "Telemetry: auth blocked");
    }
    let _ = _reason;
}

pub fn record_auth_failed_reason(_reason: &str) {
    #[cfg(feature = "server")]
    {
        tracing::warn!(reason = _reason, "Telemetry: auth failed");
    }
    let _ = _reason;
}

pub fn record_auth_success(_provider: &str, _method: &str) {
    #[cfg(feature = "server")]
    {
        tracing::info!(provider = _provider, method = _method, "Telemetry: auth success");
    }
    let _ = (_provider, _method);
}

// ═══════════════════════════════════════════════════════════════
//  Memory
// ═══════════════════════════════════════════════════════════════

pub fn record_memory_injected(_count: usize, _age_ms: u64) {
    #[cfg(feature = "server")]
    {
        tracing::debug!(count = _count, age_ms = _age_ms, "Telemetry: memory injected");
    }
    let _ = (_count, _age_ms);
}
