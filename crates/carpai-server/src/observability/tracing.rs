//! Observability — tracing infrastructure (OTLP or structured logs)
//! v1.0 simplified: structured logging, OTLP optional via config

use tracing::info;

/// Initialize tracing (v1.0: structured logging mode)
pub fn init_tracing(service_name: &str) {
    tracing_subscriber::fmt().json().with_env_filter("info").init();
    info!("Tracing initialized (structured logging mode) for {}", service_name);
}

/// Create agent turn span
pub fn trace_agent_turn(turn_id: &str) -> tracing::Span {
    tracing::info_span!("agent.turn", turn_id = %turn_id, service = "carpai-agent")
}

/// Create gRPC call span
pub fn trace_grpc_call(service: &str, method: &str) -> tracing::Span {
    tracing::info_span!("grpc.call", grpc.service=%service, grpc.method=%method)
}

/// Create MCP tool span
pub fn trace_mcp_tool(server: &str, tool: &str) -> tracing::Span {
    tracing::info_span!("mcp.tool", mcp.server=%server, mcp.tool=%tool)
}
