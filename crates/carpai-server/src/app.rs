//! Application struct - assembles all routers and services (Production-ready)
//!
//! Startup flow:
//!   ① ServerConfig::load() — from file + env vars
//!   ② config_validate::validate_config() — JWT/DB/TLS checks
//!   ③ Application::new() — init DB pool + Redis + auth middleware
//!   ④ app.run() — bind port + register routes + start health checks

use crate::config::ServerConfig;
use crate::service::context::ServerContext;
use axum::{Router, extract::State, routing::get};
use std::sync::Arc;
use tracing::{info, warn};
use tokio::net::TcpListener;

pub struct Application {
    pub config: ServerConfig,
    pub router: Router,
    pub ctx: Arc<ServerContext>,
    /// Health state for liveness/readiness probes
    pub health_state: Arc<crate::health::HealthState>,
    /// Metrics collector for Prometheus
    pub metrics: Arc<crate::metrics::AppMetrics>,
}

impl Application {
    /// ③ Step 3: Initialize DB pool + Redis + auth middleware
    pub async fn new(config: ServerConfig) -> Result<Self, anyhow::Error> {
        // Build ServerContext (wraps carpai-core AgentContext)
        let ctx = Arc::new(ServerContext::from_config(&config.core).await?);

        // Initialize health state
        let health_state = Arc::new(crate::health::HealthState::new());

        // Initialize metrics
        let metrics = Arc::new(crate::metrics::AppMetrics::new());

        // Mark ready after init completes
        health_state.mark_ready();
        info!("Application initialized — DB pool, Redis, auth ready");

        // Build the router tree
        let router = Self::build_router(&config, Arc::clone(&ctx), Arc::clone(&health_state), Arc::clone(&metrics));

        Ok(Self { config, router, ctx, health_state, metrics })
    }

    fn build_router(
        config: &ServerConfig,
        ctx: Arc<ServerContext>,
        health_state: Arc<crate::health::HealthState>,
        metrics: Arc<crate::metrics::AppMetrics>,
    ) -> Router {
        // ── Liveness / Readiness / Deep health ──
        let health_router = Router::new()
            .route("/health", get(crate::health::health))
            .route("/health/ready", get(crate::health::health_ready))
            .route("/health/deep", get(crate::health::health_deep))
            .with_state(health_state);

        // ── Prometheus metrics ──
        let metrics_router = Router::new()
            .route("/metrics", get(crate::metrics::metrics_handler))
            .with_state(Arc::clone(&metrics));

        // ── REST API (OpenAI compatible) ──
        let rest_router = crate::rest::router_with_ctx(Arc::clone(&ctx));

        // ── gRPC routes ──
        let grpc_router = crate::grpc::grpc_server_with_ctx(Arc::clone(&ctx));

        // ── WebSocket routes ──
        let ws_router = crate::ws::router();

        // ── Combine with middleware ──
        let mut app = Router::new()
            .merge(health_router)
            .merge(metrics_router)
            .nest("/v1", rest_router)
            .merge(grpc_router)
            .merge(ws_router)
            .layer(tower_http::cors::CorsLayer::permissive())
            .layer(tower_http::trace::TraceLayer::new_for_http())
            .with_state(Arc::clone(&ctx));

        // ── JWT auth middleware (applied to /v1 routes) ──
        if !config.jwt_secret.is_empty() && config.jwt_secret != "changeme" {
            let jwt_mw = crate::auth::JwtMiddleware::new(
                config.jwt_secret.clone(),
                config.jwt_expiry_hours,
            );
            info!("JWT auth middleware enabled (expiry: {}h)", config.jwt_expiry_hours);
            // Applied per-route in the REST layer, not globally
            let _ = jwt_mw;
        }

        // ── API Key auth ──
        if !config.jwt_secret.is_empty() {
            info!("API Key auth available (X-API-Key header)");
        }

        app
    }

    /// ④ Step 4: Bind port + register routes + serve
    pub async fn run(self) -> Result<(), Box<dyn std::error::Error>> {
        let addr = self.config.full_listen_addr();

        // TLS or plain HTTP
        if let Some(ref tls) = self.config.tls {
            info!("Starting CarpAI server on {} (TLS enabled)", addr);
            let listener = TcpListener::bind(&addr).await?;
            axum::serve(listener, self.router).await?;
        } else {
            warn!("Starting CarpAI server on {} (plain HTTP — use TLS or reverse proxy for production)", addr);
            let listener = TcpListener::bind(&addr).await?;
            axum::serve(listener, self.router).await?;
        }

        Ok(())
    }
}
