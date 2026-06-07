//! 企业级速率限制器 — API 请求限流与配额管理
//!
//! P3 计划: 对接 crates/carpai-server/src/enterprise/quota.rs

use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

/// 速率限制器 — 基于滑动窗口算法
pub struct RateLimiter {
    windows: Arc<RwLock<HashMap<String, RateLimitWindow>>>,
    max_requests: u32,
    window_secs: u64,
}

impl RateLimiter {
    pub fn new(max_requests: u32, window_secs: u64) -> Self {
        Self {
            windows: Arc::new(RwLock::new(HashMap::new())),
            max_requests,
            window_secs,
        }
    }

    /// 检查请求是否允许通过
    pub async fn allow_request(&self, key: &str) -> RateLimitResult {
        let mut windows = self.windows.write().await;
        let now = std::time::SystemTime::now();
        let window = windows
            .entry(key.to_string())
            .or_insert_with(|| RateLimitWindow::new(self.window_secs));

        if window.try_consume(now, self.max_requests) {
            RateLimitResult::Allowed
        } else {
            let retry_after = window.reset_in(now);
            RateLimitResult::RetryAfter(retry_after)
        }
    }
}

#[derive(Debug)]
pub enum RateLimitResult {
    Allowed,
    RetryAfter(u64),
}

struct RateLimitWindow {
    requests: Vec<std::time::SystemTime>,
    window_secs: u64,
}

impl RateLimitWindow {
    fn new(window_secs: u64) -> Self {
        Self { requests: vec![], window_secs }
    }

    fn try_consume(&mut self, now: std::time::SystemTime, max: u32) -> bool {
        let cutoff = now - std::time::Duration::from_secs(self.window_secs);
        self.requests.retain(|t| *t > cutoff);
        if self.requests.len() < max as usize {
            self.requests.push(now);
            true
        } else {
            false
        }
    }

    fn reset_in(&self, now: std::time::SystemTime) -> u64 {
        self.requests.first()
            .and_then(|t| {
                let remaining = *t + std::time::Duration::from_secs(self.window_secs);
                remaining.duration_since(now).ok().map(|d| d.as_secs())
            })
            .unwrap_or(0)
    }
}
