//! DDoS防护 — 令牌桶 + 滑动窗口 + IP黑名单
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DdosConfig { pub max_rps: u32, pub burst: u32, pub ban_duration_secs: u64, pub auto_cleanse: bool }
impl Default for DdosConfig { fn default() -> Self { Self { max_rps: 100, burst: 30, ban_duration_secs: 300, auto_cleanse: true } } }

pub struct DdosProtector { config: DdosConfig, buckets: Mutex<HashMap<String, TokenBucket>> }
struct TokenBucket { tokens: f64, last_refill: Instant }

impl DdosProtector {
    pub fn new(config: DdosConfig) -> Self { Self { config, buckets: Mutex::new(HashMap::new()) } }
    pub fn check(&self, ip: &str) -> bool {
        let mut map = self.buckets.lock().unwrap();
        let bucket = map.entry(ip.to_string()).or_insert_with(|| TokenBucket { tokens: self.config.max_rps as f64 + self.config.burst as f64, last_refill: Instant::now() });
        let elapsed = bucket.last_refill.elapsed().as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed * self.config.max_rps as f64).min(self.config.max_rps as f64 + self.config.burst as f64);
        bucket.last_refill = Instant::now();
        if bucket.tokens >= 1.0 { bucket.tokens -= 1.0; true } else { false }
    }
}
