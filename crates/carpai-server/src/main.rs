//! CarpAI Server binary entry point

use carpai_server::{Application, ServerConfig};
use carpai_server::config_validate;
use tracing::{info, warn, error};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Initialize OpenTelemetry tracing (OTLP → Jaeger/Zipkin, or structured log fallback)
    carpai_server::observability::tracing::init_tracing("carpai-server");

    // Load configuration
    let config_path = std::env::var("CARPAI_CONFIG")
        .unwrap_or_else(|_| "/etc/carpai/server.toml".to_string());
    let config = ServerConfig::load(std::path::Path::new(&config_path))?;

    info!("CarpAI Server v{}", env!("CARGO_PKG_VERSION"));
    info!("Configuration loaded from {}", config_path);

    // 🔴 P0: Validate configuration before starting
    let validation = config_validate::validate_config(&config);
    for warning in &validation.warnings {
        warn!("Config warning: {}", warning);
    }
    for err in &validation.errors {
        error!("Config error: {}", err);
    }
    if !validation.is_valid() {
        eprintln!();
        eprintln!("FATAL: Configuration validation failed with {} error(s):", validation.errors.len());
        for err in &validation.errors {
            eprintln!("  - {}", err);
        }
        eprintln!();
        eprintln!("Fix the above errors and restart. See docs for configuration reference.");
        std::process::exit(1);
    }

    // Create and run application (async initialization now required)
    let app = Application::new(config).await?;
    app.run().await?;

    Ok(())
}
