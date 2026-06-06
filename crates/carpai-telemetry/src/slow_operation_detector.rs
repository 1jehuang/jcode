//! SlowOperationDetector — 慢请求检测 (>10s 自动标记)
use std::time::{Duration, Instant};
use tracing::warn;

/// 慢操作检测器
pub struct SlowOperationDetector {
    threshold: Duration,
}

impl SlowOperationDetector {
    pub fn new(threshold_ms: u64) -> Self {
        Self {
            threshold: Duration::from_millis(threshold_ms),
        }
    }

    /// 检测操作是否超时
    pub fn check(&self, start: Instant, operation: &str, extra: &str) -> bool {
        let elapsed = start.elapsed();
        if elapsed > self.threshold {
            warn!(
                operation = operation,
                elapsed_ms = elapsed.as_millis(),
                extra = extra,
                "⚠️ Slow operation detected"
            );
            true
        } else {
            false
        }
    }
}

impl Default for SlowOperationDetector {
    fn default() -> Self {
        Self::new(crate::SLOW_OPERATION_THRESHOLD_MS)
    }
}
