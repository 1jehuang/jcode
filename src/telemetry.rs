//! Telemetry module — 22桩函数，CLI零开销，Server模式tracing日志
//! 完整 OTel 实现位于 crates/carpai-telemetry (7模块)

#[derive(Debug, Clone, Copy)]
pub enum SessionEndReason { NormalExit, Unknown }

// Session
pub fn begin_session_with_parent(p: &str, m: &str, _pid: Option<String>, _a: bool) {
    #[cfg(feature = "server")] { tracing::info!(provider=p, model=m, "Telemetry: session begin"); }
    let _ = (p, m, _pid, _a);
}
pub fn end_session_with_reason(_p: &str, _m: &str, r: SessionEndReason) { let _ = (_p, _m, r); }
pub fn record_crash(_p: &str, _m: &str, r: SessionEndReason) { let _ = (_p, _m, r); }

// Turn
pub fn record_turn() { #[cfg(feature = "server")] { tracing::debug!("Telemetry: turn"); } }
pub fn record_assistant_response() {}
pub fn record_user_cancelled() { #[cfg(feature = "server")] { tracing::info!("Telemetry: user cancelled"); } }
pub fn record_auto_continue_completed(_c: u32, _d: u64, _dr: bool) {
    #[cfg(feature = "server")] { tracing::debug!(count=_c, dur=_d, "Telemetry: auto-continue"); }
}

// Token
pub fn record_token_usage(i: u64, o: u64, cr: Option<u64>, cc: Option<u64>) {
    #[cfg(feature = "server")] { tracing::info!(input=i, output=o, cache_read=cr, cache_create=cc, "Telemetry: token"); }
    let _ = (i, o, cr, cc);
}

// Tool
pub fn record_tool_call() { #[cfg(feature = "server")] { tracing::debug!("Telemetry: tool call"); } }
pub fn record_tool_failure() { #[cfg(feature = "server")] { tracing::warn!("Telemetry: tool failure"); } }
pub fn record_tool_execution(n: &str, _inp: &serde_json::Value, s: bool, l: u64) {
    #[cfg(feature = "server")] { tracing::info!(tool=n, success=s, latency_ms=l, "Telemetry: tool executed"); }
    let _ = (n, s, l);
}

// Connection / Setup / Auth / Memory
pub fn record_connection_type(c: &str) { let _ = c; }
pub fn record_setup_step_once(t: &str) { let _ = t; }
pub fn record_provider_selected(id: &str) { let _ = id; }
pub fn record_auth_started(id: &str, k: &str) { let _ = (id, k); }
pub fn record_auth_surface_blocked_reason(_p: &str, _k: &str, r: &str) { let _ = (_p, _k, r); }
pub fn record_auth_failed_reason(_p: &str, _k: &str, r: &str) { let _ = (_p, _k, r); }
pub fn record_auth_success(p: &str, m: &str) { let _ = (p, m); }
pub fn record_memory_injected(c: usize, a: u64) { let _ = (c, a); }
