//! Telemetry module — stub for CLI mode (full impl in carpai-server for server mode)
//!
//! 所有函数在 CLI 模式下为空操作。Server 模式下由 carpai-server 的完整实现替代。

/// Session end reason enum (matches carpai-usage-types definition)
#[derive(Debug, Clone, Copy)]
pub enum SessionEndReason {
    NormalExit,
    Unknown,
}

// --- Session lifecycle ---
pub fn begin_session_with_parent(_parent_id: &str) {}
pub fn end_session_with_reason(_reason: SessionEndReason) {}
pub fn record_crash(_reason: SessionEndReason) {}

// --- Turn lifecycle ---
pub fn record_turn() {}
pub fn record_assistant_response() {}
pub fn record_user_cancelled() {}
pub fn record_auto_continue_completed(_duration_ms: u64) {}

// --- Token usage ---
pub fn record_token_usage(
    _input: u64,
    _output: u64,
    _cache_read: Option<u64>,
    _cache_creation: Option<u64>,
) {}

// --- Tool execution ---
pub fn record_tool_call() {}
pub fn record_tool_failure() {}
pub fn record_tool_execution(_name: &str, _input: &str, _success: bool, _latency_ms: u64) {}

// --- Connection ---
pub fn record_connection_type(_connection: &str) {}

// --- Setup ---
pub fn record_setup_step_once(_tag: &str) {}

// --- Provider / Auth ---
pub fn record_provider_selected(_id: &str) {}
pub fn record_auth_started(_id: &str, _kind: &str) {}
pub fn record_auth_surface_blocked_reason(_reason: &str) {}
pub fn record_auth_failed_reason(_reason: &str) {}
pub fn record_auth_success(_provider: &str, _method: &str) {}

// --- Memory ---
pub fn record_memory_injected(_count: usize, _age_ms: u64) {}
