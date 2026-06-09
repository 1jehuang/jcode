//! Step 3: OpenTelemetry distributed tracing — OTLP export + Jaeger/Zipkin
//!
//! 全链路追踪: Agent Turn → gRPC → MCP Tool → LLM Provider → Response
//! 对比竞品: Claude Code/Cursor 均有内置分布式追踪

use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter, Registry};

/// Initialize tracing with OpenTelemetry OTLP support
pub fn init_tracing(service_name: &str) {
    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info"));

    // Build subscriber layers
    let fmt_layer = tracing_subscriber::fmt::layer()
        .with_target(true)
        .with_thread_ids(true);

    let registry = Registry::default()
        .with(env_filter)
        .with(fmt_layer);

    // OpenTelemetry OTLP — enabled via OTEL_EXPORTER_OTLP_ENDPOINT env var
    if let Ok(endpoint) = std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT") {
        match init_otel_tracer(service_name, &endpoint) {
            Ok(Some(tracer_provider)) => {
                let otel_layer = tracing_opentelemetry::layer()
                    .with_tracer(tracer_provider);

                registry
                    .with(otel_layer)
                    .try_init()
                    .expect("Failed to init tracing with OTLP");

                tracing::info!(
                    service_name,
                    otlp_endpoint = %endpoint,
                    "OpenTelemetry tracing enabled — exporting to OTLP collector"
                );
                return;
            }
            Err(e) => {
                tracing::warn!("Failed to initialize OTLP exporter: {}", e);
            }
            _ => {}
        }
    }

    // Fallback: no OTLP, just structured logging
    registry.try_init().expect("Failed to init tracing");
    tracing::info!(service_name, "Tracing initialized (structured logging mode)");
}

/// Initialize OpenTelemetry tracer provider with OTLP gRPC exporter
fn init_otel_tracer(
    service_name: &str,
    endpoint: &str,
) -> Result<Option<opentelemetry_sdk::trace::TracerProvider>, Box<dyn std::error::Error>> {
    use opentelemetry::trace::TracerProvider;
    use opentelemetry_otlp::WithExportConfig;
    use opentelemetry_sdk::trace::{RandomIdGenerator, Sampler, TracerProvider as SdkTracerProvider};

    let exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_tonic()
        .with_endpoint(endpoint)
        .build()?;

    let provider = SdkTracerProvider::builder()
        .with_batch_exporter(exporter, opentelemetry_sdk::runtime::TokioCurrentThread)
        .with_sampler(Sampler::AlwaysOn)
        .with_id_generator(RandomIdGenerator::default())
        .with_resource(
            opentelemetry_sdk::Resource::new(vec![
                opentelemetry::KeyValue::new(
                    opentelemetry_semantic_conventions::resource::SERVICE_NAME,
                    service_name.to_string(),
                ),
                opentelemetry::KeyValue::new(
                    "carpai.version",
                    env!("CARGO_PKG_VERSION"),
                ),
            ]),
        )
        .build();

    Ok(Some(provider))
}

/// 创建业务 Span — Agent Turn 追踪
///
/// 使用方式:
/// ```ignore
/// let span = tracing::info_span!("agent.turn", turn_id = id);
/// let _guard = span.enter();
/// // ... agent logic ...
/// ```
pub fn trace_agent_turn(turn_id: &str) -> tracing::Span {
    tracing::info_span!(
        "agent.turn",
        turn_id = %turn_id,
        service = "carpai-agent",
    )
}

/// 创建 gRPC 调用 Span
pub fn trace_grpc_call(service: &str, method: &str) -> tracing::Span {
    tracing::info_span!(
        "grpc.call",
        grpc.service = %service,
        grpc.method = %method,
    )
}

/// 创建 MCP Tool Span
pub fn trace_mcp_tool(server: &str, tool: &str) -> tracing::Span {
    tracing::info_span!(
        "mcp.tool",
        mcp.server = %server,
        mcp.tool = %tool,
    )
}
