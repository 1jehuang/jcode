//! ResourceMonitor — CPU / Memory / Heap 资源监控
use serde::{Deserialize, Serialize};

/// 资源快照
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceSnapshot {
    pub memory_used_mb: u64,
    pub memory_total_mb: u64,
    pub cpu_usage_percent: Option<f64>,
    pub uptime_secs: u64,
}

/// 资源监控器
pub struct ResourceMonitor {
    start_time: std::time::Instant,
}

impl ResourceMonitor {
    pub fn new() -> Self {
        Self {
            start_time: std::time::Instant::now(),
        }
    }

    /// 获取当前系统资源快照
    pub async fn snapshot(&self) -> ResourceSnapshot {
        let memory_used = Self::get_memory_used_mb();
        let memory_total = Self::get_memory_total_mb();

        ResourceSnapshot {
            memory_used_mb: memory_used,
            memory_total_mb: memory_total,
            cpu_usage_percent: None, // 需要多次采样计算
            uptime_secs: self.start_time.elapsed().as_secs(),
        }
    }

    fn get_memory_used_mb() -> u64 {
        #[cfg(target_os = "linux")]
        {
            if let Ok(stat) = std::fs::read_to_string("/proc/self/status") {
                for line in stat.lines() {
                    if line.starts_with("VmRSS:") {
                        let kb: u64 = line
                            .split_whitespace()
                            .nth(1)
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(0);
                        return kb / 1024;
                    }
                }
            }
        }
        #[cfg(target_os = "macos")]
        {
            return 0; // macOS: 需要 mach_task_basic_info
        }
        #[cfg(windows)]
        {
            return 0; // Windows: 需要 GetProcessMemoryInfo
        }
        0
    }

    fn get_memory_total_mb() -> u64 {
        #[cfg(target_os = "linux")]
        {
            if let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo") {
                for line in meminfo.lines() {
                    if line.starts_with("MemTotal:") {
                        let kb: u64 = line
                            .split_whitespace()
                            .nth(1)
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(0);
                        return kb / 1024;
                    }
                }
            }
        }
        sysinfo::System::new_all()
            .total_memory()
            .saturating_div(1024 * 1024)
    }
}

impl Default for ResourceMonitor {
    fn default() -> Self {
        Self::new()
    }
}
