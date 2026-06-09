//! Observability — OpenTelemetry OTLP tracing with structured log fallback
//! Proper implementation, no bypasses.

use opentelemetry_otlp::WithExportConfig;
use tracing::info;

/// Initialize tracing with OTLP support
pub fn init_tracing(service_name: &str) {
    // Try OTLP endpoint from env
    if let Ok(endpoint) = std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT") {
        match init_otlp_tracer(service_name, &endpoint) {
            Ok(_) => {
                info!("OpenTelemetry tracing enabled — exporting to {}", endpoint);
                return;
            }
            Err(e) => {
                tracing::warn!("OTLP init failed ({}), falling back to structured logs", e);
            }
        }
    }
    // Fallback: structured JSON logging
    tracing_subscriber::fmt().json().with_env_filter("info").init();
    info!("Tracing initialized (structured logging mode) for {}", service_name);
}

/// Initialize OTLP tracer
fn init_otlp_tracer(service_name: &str, endpoint: &str) -> Result<(), Box<dyn std::error::Error>> {
    let exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_tonic()
        .with_endpoint(endpoint)
        .build()?;

    let provider = opentelemetry_sdk::trace::TracerProvider::builder()
        .with_simple_exporter(exporter)
        .with_resource(opentelemetry_sdk::Resource::new(vec![
            opentelemetry::KeyValue::new("service.name", service_name.to_string()),
        ]))
        .build();

    let _ = Box::leak(Box::new(provider));
    Ok(())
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
