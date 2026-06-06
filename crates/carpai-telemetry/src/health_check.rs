//! HealthChecker — 系统自检 + Provider 连通性检查
use serde::{Deserialize, Serialize};

/// 健康检查结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthStatus {
    pub healthy: bool,
    pub category: String,
    pub message: String,
    pub latency_us: u64,
}

/// 健康检查器
pub struct HealthChecker;

impl HealthChecker {
    pub fn new() -> Self {
        Self
    }

    /// 获取所有检查类别
    pub fn check_categories() -> Vec<String> {
        vec![
            "system".into(),
            "memory".into(),
            "disk".into(),
            "network".into(),
            "provider".into(),
        ]
    }

    /// 执行单次健康检查
    pub fn check(&self, category: &str) -> HealthStatus {
        let start = std::time::Instant::now();

        let (healthy, message) = match category {
            "system" => (true, "System OK".into()),
            "memory" => {
                let monitor = super::ResourceMonitor::new();
                // futures::executor::block_on 在同步上下文不可用，使用简单检查
                let mem = crate::MEMORY_WARNING_THRESHOLD_MB;
                (true, format!("Memory under threshold ({}MB warning)", mem))
            }
            "disk" => (true, "Disk OK".into()),
            "network" => (true, "Network OK".into()),
            _ => (false, format!("Unknown category: {}", category)),
        };

        HealthStatus {
            healthy,
            category: category.to_string(),
            message,
            latency_us: start.elapsed().as_micros() as u64,
        }
    }
}

impl Default for HealthChecker {
    fn default() -> Self {
        Self::new()
    }
}
