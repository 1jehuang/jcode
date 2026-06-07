//! 企业级指标收集 — Prometheus 指标导出与聚合
//!
//! P3 计划: 对接 crates/carpai-server/src/enterprise/metrics.rs

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// 企业指标收集器
#[derive(Clone)]
pub struct EnterpriseMetrics {
    inner: Arc<MetricsInner>,
}

struct MetricsInner {
    requests_total: AtomicU64,
    tokens_input_total: AtomicU64,
    tokens_output_total: AtomicU64,
    active_users: AtomicU64,
    active_sessions: AtomicU64,
    errors_total: AtomicU64,
    quota_exceeded_total: AtomicU64,
}

impl EnterpriseMetrics {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(MetricsInner {
                requests_total: AtomicU64::new(0),
                tokens_input_total: AtomicU64::new(0),
                tokens_output_total: AtomicU64::new(0),
                active_users: AtomicU64::new(0),
                active_sessions: AtomicU64::new(0),
                errors_total: AtomicU64::new(0),
                quota_exceeded_total: AtomicU64::new(0),
            }),
        }
    }

    pub fn inc_requests(&self) { self.inner.requests_total.fetch_add(1, Ordering::Relaxed); }
    pub fn inc_tokens_input(&self, n: u64) { self.inner.tokens_input_total.fetch_add(n, Ordering::Relaxed); }
    pub fn inc_tokens_output(&self, n: u64) { self.inner.tokens_output_total.fetch_add(n, Ordering::Relaxed); }
    pub fn inc_errors(&self) { self.inner.errors_total.fetch_add(1, Ordering::Relaxed); }
    pub fn inc_quota_exceeded(&self) { self.inner.quota_exceeded_total.fetch_add(1, Ordering::Relaxed); }
    pub fn set_active_users(&self, n: u64) { self.inner.active_users.store(n, Ordering::Relaxed); }
    pub fn set_active_sessions(&self, n: u64) { self.inner.active_sessions.store(n, Ordering::Relaxed); }

    /// 导出为 Prometheus 格式字符串
    pub fn to_prometheus_text(&self) -> String {
        let mut output = String::new();
        output.push_str(&format!(
            "# HELP carpai_requests_total Total API requests\n\
             # TYPE carpai_requests_total counter\n\
             carpai_requests_total {}\n",
            self.inner.requests_total.load(Ordering::Relaxed)
        ));
        output.push_str(&format!(
            "# HELP carpai_tokens_input_total Total input tokens\n\
             # TYPE carpai_tokens_input_total counter\n\
             carpai_tokens_input_total {}\n",
            self.inner.tokens_input_total.load(Ordering::Relaxed)
        ));
        output.push_str(&format!(
            "# HELP carpai_tokens_output_total Total output tokens\n\
             # TYPE carpai_tokens_output_total counter\n\
             carpai_tokens_output_total {}\n",
            self.inner.tokens_output_total.load(Ordering::Relaxed)
        ));
        output.push_str(&format!(
            "# HELP carpai_active_users Current active users\n\
             # TYPE carpai_active_users gauge\n\
             carpai_active_users {}\n",
            self.inner.active_users.load(Ordering::Relaxed)
        ));
        output.push_str(&format!(
            "# HELP carpai_active_sessions Current active sessions\n\
             # TYPE carpai_active_sessions gauge\n\
             carpai_active_sessions {}\n",
            self.inner.active_sessions.load(Ordering::Relaxed)
        ));
        output
    }

    /// 导出 JSON 摘要
    pub fn summary(&self) -> EnterpriseMetricsSummary {
        EnterpriseMetricsSummary {
            requests_total: self.inner.requests_total.load(Ordering::Relaxed),
            tokens_input_total: self.inner.tokens_input_total.load(Ordering::Relaxed),
            tokens_output_total: self.inner.tokens_output_total.load(Ordering::Relaxed),
            active_users: self.inner.active_users.load(Ordering::Relaxed),
            active_sessions: self.inner.active_sessions.load(Ordering::Relaxed),
            errors_total: self.inner.errors_total.load(Ordering::Relaxed),
            quota_exceeded_total: self.inner.quota_exceeded_total.load(Ordering::Relaxed),
        }
    }
}

impl Default for EnterpriseMetrics {
    fn default() -> Self { Self::new() }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct EnterpriseMetricsSummary {
    pub requests_total: u64,
    pub tokens_input_total: u64,
    pub tokens_output_total: u64,
    pub active_users: u64,
    pub active_sessions: u64,
    pub errors_total: u64,
    pub quota_exceeded_total: u64,
}
