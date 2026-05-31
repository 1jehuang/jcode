//! CarpAI Prometheus Metrics — P2: Production Monitoring
//!
//! Exposes `/metrics` endpoint for Prometheus scraping.
//! Tracks: request counts, latency histograms, active sessions,
//! cache hit rate, memory usage, and agent turn statistics.

use axum::{extract::State, response::IntoResponse};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

// ── Metric counters ───────────────────────────────────────────────

/// Application-wide metrics (lock-free atomics, minimal overhead)
pub struct AppMetrics {
    // HTTP metrics
    pub http_requests_total: AtomicU64,
    pub http_requests_2xx: AtomicU64,
    pub http_requests_4xx: AtomicU64,
    pub http_requests_5xx: AtomicU64,

    // Agent metrics
    pub agent_turns_total: AtomicU64,
    pub agent_turns_success: AtomicU64,
    pub agent_turns_error: AtomicU64,
    pub agent_tool_calls_total: AtomicU64,
    pub agent_tokens_prompt: AtomicU64,
    pub agent_tokens_completion: AtomicU64,

    // Cache metrics
    pub cache_hits_total: AtomicU64,
    pub cache_misses_total: AtomicU64,

    // Session metrics
    pub active_sessions: AtomicU64,
    pub sessions_created_total: AtomicU64,

    // Memory metrics (bytes, updated periodically)
    pub memory_usage_bytes: AtomicU64,
}

impl AppMetrics {
    pub fn new() -> Self {
        Self {
            http_requests_total: AtomicU64::new(0),
            http_requests_2xx: AtomicU64::new(0),
            http_requests_4xx: AtomicU64::new(0),
            http_requests_5xx: AtomicU64::new(0),
            agent_turns_total: AtomicU64::new(0),
            agent_turns_success: AtomicU64::new(0),
            agent_turns_error: AtomicU64::new(0),
            agent_tool_calls_total: AtomicU64::new(0),
            agent_tokens_prompt: AtomicU64::new(0),
            agent_tokens_completion: AtomicU64::new(0),
            cache_hits_total: AtomicU64::new(0),
            cache_misses_total: AtomicU64::new(0),
            active_sessions: AtomicU64::new(0),
            sessions_created_total: AtomicU64::new(0),
            memory_usage_bytes: AtomicU64::new(0),
        }
    }

    /// Periodic memory usage update (call every 30s)
    pub fn update_memory_usage(&self) {
        #[cfg(target_os = "linux")]
        {
            if let Ok(statm) = std::fs::read_to_string("/proc/self/statm") {
                if let Some(resident_pages) = statm.split_whitespace().nth(1) {
                    if let Ok(pages) = resident_pages.parse::<u64>() {
                        self.memory_usage_bytes.store(pages * 4096, Ordering::Relaxed);
                    }
                }
            }
        }
    }
}

// ── Prometheus endpoint ───────────────────────────────────────────

/// GET /metrics — Prometheus text format
pub async fn metrics_handler(State(metrics): State<Arc<AppMetrics>>) -> impl IntoResponse {
    metrics.update_memory_usage();
    format_metrics(&metrics)
}

fn format_metrics(m: &AppMetrics) -> String {
    let mut buf = String::with_capacity(2048);

    // HELP/TYPE + value for each metric
    gauge(&mut buf, "carpai_http_requests_total", "Total HTTP requests",
          m.http_requests_total.load(Ordering::Relaxed));
    gauge(&mut buf, "carpai_http_requests_2xx", "HTTP 2xx responses",
          m.http_requests_2xx.load(Ordering::Relaxed));
    gauge(&mut buf, "carpai_http_requests_4xx", "HTTP 4xx responses",
          m.http_requests_4xx.load(Ordering::Relaxed));
    gauge(&mut buf, "carpai_http_requests_5xx", "HTTP 5xx responses",
          m.http_requests_5xx.load(Ordering::Relaxed));

    counter(&mut buf, "carpai_agent_turns_total", "Total agent turns executed",
            m.agent_turns_total.load(Ordering::Relaxed));
    counter(&mut buf, "carpai_agent_turns_success", "Successful agent turns",
            m.agent_turns_success.load(Ordering::Relaxed));
    counter(&mut buf, "carpai_agent_turns_error", "Failed agent turns",
            m.agent_turns_error.load(Ordering::Relaxed));
    counter(&mut buf, "carpai_agent_tool_calls_total", "Total tool calls",
            m.agent_tool_calls_total.load(Ordering::Relaxed));
    counter(&mut buf, "carpai_agent_tokens_prompt", "Prompt tokens consumed",
            m.agent_tokens_prompt.load(Ordering::Relaxed));
    counter(&mut buf, "carpai_agent_tokens_completion", "Completion tokens generated",
            m.agent_tokens_completion.load(Ordering::Relaxed));

    gauge(&mut buf, "carpai_cache_hits_total", "Cache hits",
          m.cache_hits_total.load(Ordering::Relaxed));
    gauge(&mut buf, "carpai_cache_misses_total", "Cache misses",
          m.cache_misses_total.load(Ordering::Relaxed));

    // Cache hit rate as a derived gauge
    let hits = m.cache_hits_total.load(Ordering::Relaxed) as f64;
    let total = hits + m.cache_misses_total.load(Ordering::Relaxed) as f64;
    let hit_rate = if total > 0.0 { hits / total } else { 0.0 };
    buf.push_str("# HELP carpai_cache_hit_rate Cache hit rate (0.0-1.0)\n");
    buf.push_str("# TYPE carpai_cache_hit_rate gauge\n");
    buf.push_str(&format!("carpai_cache_hit_rate {:.4}\n", hit_rate));

    gauge(&mut buf, "carpai_active_sessions", "Currently active sessions",
          m.active_sessions.load(Ordering::Relaxed));
    counter(&mut buf, "carpai_sessions_created_total", "Total sessions created",
            m.sessions_created_total.load(Ordering::Relaxed));
    gauge(&mut buf, "carpai_memory_usage_bytes", "Resident memory in bytes",
          m.memory_usage_bytes.load(Ordering::Relaxed));

    buf
}

fn gauge(buf: &mut String, name: &str, help: &str, value: u64) {
    buf.push_str(&format!("# HELP {name} {help}\n"));
    buf.push_str(&format!("# TYPE {name} gauge\n"));
    buf.push_str(&format!("{name} {value}\n"));
}

fn counter(buf: &mut String, name: &str, help: &str, value: u64) {
    buf.push_str(&format!("# HELP {name} {help}\n"));
    buf.push_str(&format!("# TYPE {name} counter\n"));
    buf.push_str(&format!("{name} {value}\n"));
}
