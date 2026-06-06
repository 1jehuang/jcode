//! MetricsCollector — 指标收集与报告
//! 导出: Counter / Histogram / Gauge 三种指标类型
use std::collections::HashMap;
use std::sync::Mutex;
use crate::types::{MetricKey, MetricValue};

/// 指标快照
#[derive(Debug, Clone)]
pub struct MetricsSnapshot {
    pub entries: HashMap<MetricKey, MetricValue>,
    pub timestamp: chrono::DateTime<chrono::Utc>,
}

/// 指标收集器 (线程安全)
pub struct MetricsCollector {
    counters: Mutex<HashMap<MetricKey, u64>>,
    histograms: Mutex<HashMap<MetricKey, Vec<f64>>>,
    gauges: Mutex<HashMap<MetricKey, f64>>,
}

impl MetricsCollector {
    pub fn new() -> Self {
        Self {
            counters: Mutex::new(HashMap::new()),
            histograms: Mutex::new(HashMap::new()),
            gauges: Mutex::new(HashMap::new()),
        }
    }

    /// 记录一个指标值
    pub fn record(&self, key: MetricKey, value: MetricValue) {
        match value {
            MetricValue::Counter(n) => {
                let mut c = self.counters.lock().unwrap();
                *c.entry(key).or_insert(0) += n;
            }
            MetricValue::Histogram(v) => {
                let mut h = self.histograms.lock().unwrap();
                h.entry(key).or_insert_with(Vec::new).push(v);
            }
            MetricValue::Gauge(v) => {
                let mut g = self.gauges.lock().unwrap();
                g.insert(key, v);
            }
        }
    }

    /// 获取完整快照
    pub fn snapshot(&self) -> MetricsSnapshot {
        let mut entries = HashMap::new();

        // Counters
        for (k, v) in self.counters.lock().unwrap().iter() {
            entries.insert(k.clone(), MetricValue::Counter(*v));
        }
        // Histograms → compute P50/P95/P99
        for (k, values) in self.histograms.lock().unwrap().iter() {
            if values.is_empty() {
                continue;
            }
            let mut sorted = values.clone();
            sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let p50 = sorted[sorted.len() / 2];
            let p95 = sorted[(sorted.len() as f64 * 0.95) as usize % sorted.len()];
            let p99 = sorted[(sorted.len() as f64 * 0.99) as usize % sorted.len()];
            let avg = sorted.iter().sum::<f64>() / sorted.len() as f64;

            // 使用复合键存储统计值
            let base = format!("{:?}", k);
            entries.insert(
                MetricKey::LlmLatencyMs { model: format!("{}_avg", base) },
                MetricValue::Histogram(avg),
            );
            entries.insert(
                MetricKey::LlmLatencyMs { model: format!("{}_p50", base) },
                MetricValue::Histogram(p50),
            );
            entries.insert(
                MetricKey::LlmLatencyMs { model: format!("{}_p95", base) },
                MetricValue::Histogram(p95),
            );
            entries.insert(
                MetricKey::LlmLatencyMs { model: format!("{}_p99", base) },
                MetricValue::Histogram(p99),
            );
        }
        // Gauges
        for (k, v) in self.gauges.lock().unwrap().iter() {
            entries.insert(k.clone(), MetricValue::Gauge(*v));
        }

        MetricsSnapshot {
            entries,
            timestamp: chrono::Utc::now(),
        }
    }

    /// 重置所有指标
    pub fn reset(&self) {
        self.counters.lock().unwrap().clear();
        self.histograms.lock().unwrap().clear();
        self.gauges.lock().unwrap().clear();
    }
}

impl Default for MetricsCollector {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_counter() {
        let c = MetricsCollector::new();
        c.record(MetricKey::SessionCreated, MetricValue::Counter(1));
        c.record(MetricKey::SessionCreated, MetricValue::Counter(2));
        let snap = c.snapshot();
        match snap.entries.get(&MetricKey::SessionCreated) {
            Some(MetricValue::Counter(n)) => assert_eq!(*n, 3),
            _ => panic!("Expected counter"),
        }
    }

    #[test]
    fn test_gauge() {
        let c = MetricsCollector::new();
        c.record(MetricKey::MemoryUsageMb, MetricValue::Gauge(512.0));
        let snap = c.snapshot();
        match snap.entries.get(&MetricKey::MemoryUsageMb) {
            Some(MetricValue::Gauge(v)) => assert!((*v - 512.0).abs() < 0.01),
            _ => panic!("Expected gauge"),
        }
    }

    #[test]
    fn test_histogram_percentiles() {
        let c = MetricsCollector::new();
        let model = "test-model".to_string();
        for latency in [10.0, 20.0, 30.0, 40.0, 50.0, 100.0, 200.0, 500.0, 800.0, 1000.0] {
            c.record(
                MetricKey::LlmLatencyMs { model: model.clone() },
                MetricValue::Histogram(latency),
            );
        }
        let snap = c.snapshot();
        assert!(!snap.entries.is_empty(), "Should have histogram stats");
    }
}
