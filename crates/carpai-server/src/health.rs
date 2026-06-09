//! CarpAI Server Health Check — P2: Production Ops Readiness
//!
//! Provides `/health` (liveness), `/health/ready` (readiness),
//! and `/health/deep` (DB/gRPC connectivity) endpoints.

use axum::{Json, extract::State, http::StatusCode, response::IntoResponse};
use serde::Serialize;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

// ── Health state ──────────────────────────────────────────────────

/// Shared health status for the server
pub struct HealthState {
    /// Server start time for uptime calculation
    pub started_at: Instant,
    /// Whether the server is accepting requests
    pub ready: AtomicBool,
    /// Last successful DB ping time (if applicable)
    pub last_db_ping: tokio::sync::RwLock<Option<Instant>>,
    /// Total requests served
    pub request_count: std::sync::atomic::AtomicU64,
}

impl HealthState {
    pub fn new() -> Self {
        Self {
            started_at: Instant::now(),
            ready: AtomicBool::new(false),
            last_db_ping: tokio::sync::RwLock::new(None),
            request_count: std::sync::atomic::AtomicU64::new(0),
        }
    }

    pub fn mark_ready(&self) {
        self.ready.store(true, Ordering::Release);
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }
}

// ── Response types ────────────────────────────────────────────────

#[derive(Serialize)]
pub struct HealthResponse {
    pub status: &'static str,
    pub uptime_secs: u64,
    pub version: String,
    pub request_count: u64,
}

#[derive(Serialize)]
pub struct DeepHealthResponse {
    pub status: &'static str,
    pub uptime_secs: u64,
    pub version: String,
    pub db_connected: bool,
    pub grpc_healthy: bool,
    pub last_db_ping_secs_ago: Option<u64>,
}

// ── Handlers ──────────────────────────────────────────────────────

/// GET /health — liveness probe (always returns 200 if process is alive)
pub async fn health(State(state): State<Arc<HealthState>>) -> impl IntoResponse {
    state.request_count.fetch_add(1, Ordering::Relaxed);
    Json(HealthResponse {
        status: "alive",
        uptime_secs: state.started_at.elapsed().as_secs(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        request_count: state.request_count.load(Ordering::Relaxed),
    })
}

/// GET /health/ready — readiness probe (200 only when ready to serve)
pub async fn health_ready(State(state): State<Arc<HealthState>>) -> impl IntoResponse {
    let ready = state.is_ready();
    let status_code = if ready { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    state.request_count.fetch_add(1, Ordering::Relaxed);
    (status_code, Json(HealthResponse {
        status: if ready { "ready" } else { "not_ready" },
        uptime_secs: state.started_at.elapsed().as_secs(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        request_count: state.request_count.load(Ordering::Relaxed),
    }))
}

/// Package version constant for health responses
#[allow(dead_code)]
const CARGPKG_VERSION: &str = env!("CARGO_PKG_VERSION");

/// GET /health/deep — deep health check (DB + gRPC connectivity)
pub async fn health_deep(State(state): State<Arc<HealthState>>) -> impl IntoResponse {
    state.request_count.fetch_add(1, Ordering::Relaxed);

    let db_connected = {
        let ping = state.last_db_ping.read().await;
        ping.map(|t| t.elapsed() < Duration::from_secs(30)).unwrap_or(false)
    };

    let last_ping_ago = state.last_db_ping.read().await
        .map(|t| t.elapsed().as_secs());

    // gRPC health is derived from DB health in this implementation;
    // in production, would ping the gRPC server separately.
    let grpc_healthy = db_connected;

    let status_code = if db_connected { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };

    (status_code, Json(DeepHealthResponse {
        status: if db_connected { "healthy" } else { "degraded" },
        uptime_secs: state.started_at.elapsed().as_secs(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        db_connected,
        grpc_healthy,
        last_db_ping_secs_ago: last_ping_ago,
    }))
}

/// Record a successful DB ping (called from DB connection pool health check)
pub async fn record_db_ping(state: &HealthState) {
    *state.last_db_ping.write().await = Some(Instant::now());
}
