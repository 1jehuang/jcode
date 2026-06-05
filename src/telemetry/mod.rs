//! Telemetry module
pub mod lifecycle;
pub mod state_support;
pub use lifecycle::*;
pub use state_support::*;
pub mod tests;

// Core telemetry functions used by agent + tools
pub fn begin_session_with_parent(session_id: &str, parent_id: Option<&str>) {}
pub fn end_session_with_reason(session_id: &str, reason: SessionEndReason) {}
pub fn record_crash(session_id: &str, reason: SessionEndReason) {}
pub fn record_token_usage(session_id: &str, prompt_tokens: u64, completion_tokens: u64) {}
pub fn record_tool_call() {}
pub fn record_tool_failure() {}
pub fn record_tool_execution(name: &str, input: &str, success: bool, latency_ms: u64) {}
pub fn record_assistant_response() {}
pub fn record_user_cancelled() {}
pub fn record_turn() {}
pub fn record_memory_injected(count: usize, age_ms: u64) {}
pub fn record_connection_type(connection: &str) {}
pub fn record_setup_step_once(step: &str) {}
pub fn record_provider_selected(id: &str) {}
pub fn record_auth_started(id: &str, kind: &str) {}
pub fn record_auth_success(id: &str, method: &str) {}
pub fn record_auth_failed_reason(reason: &str) {}
pub fn record_auth_surface_blocked_reason(reason: &str) {}
pub fn record_auto_continue_completed(duration_ms: u64) {}

pub enum SessionEndReason { NormalExit, Crash(String), Unknown }
