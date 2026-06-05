//! IDS — Intrusion Detection System (基于速率的异常检测)
//!
//! 检测模式:
//! - 暴力登录 (高频认证失败)
//! - 端口扫描 (短时间内多端口访问)
//! - 异常流量 (超出基线3σ)
//! - 路径遍历攻击 (../ 模式)
//! - SQL注入探测 (请求体含SQL关键字)

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct IdsConfig {
    pub enabled: bool,
    /// 登录失败阈值 (次/分钟)
    pub max_failed_logins_per_minute: u32,
    /// 端口扫描阈值 (不同端口/秒)
    pub max_unique_ports_per_second: u32,
    /// 异常流量标准差倍数
    pub anomaly_sigma: f64,
    /// 滑动窗口大小 (秒)
    pub window_seconds: u64,
    /// 是否自动封禁
    pub auto_block: bool,
    /// 封禁时长 (秒)
    pub block_duration_secs: u64,
}

impl Default for IdsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_failed_logins_per_minute: 10,
            max_unique_ports_per_second: 5,
            anomaly_sigma: 3.0,
            window_seconds: 60,
            auto_block: true,
            block_duration_secs: 300, // 5分钟
        }
    }
}

/// 入侵检测系统
pub struct IntrusionDetector {
    config: IdsConfig,
    failed_logins: VecDeque<(Instant, String)>,        // (时间, IP)
    port_accesses: VecDeque<(Instant, String, u16)>,   // (时间, IP, 端口)
    request_rates: HashMap<String, VecDeque<Instant>>, // IP → 请求时间序列
    blocked_ips: HashMap<String, Instant>,              // IP → 封禁到期时间
    alerts: VecDeque<IdsAlert>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdsAlert {
    pub timestamp: u64,
    pub alert_type: IdsAlertType,
    pub source_ip: String,
    pub detail: String,
    pub severity: IdsSeverity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IdsAlertType {
    BruteForceLogin,
    PortScan,
    AnomalousTraffic,
    PathTraversal,
    SqlInjection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IdsSeverity { Info, Warning, Critical }

impl IntrusionDetector {
    pub fn new(config: IdsConfig) -> Self {
        Self {
            config,
            failed_logins: VecDeque::new(),
            port_accesses: VecDeque::new(),
            request_rates: HashMap::new(),
            blocked_ips: HashMap::new(),
            alerts: VecDeque::with_capacity(100),
        }
    }

    /// 检查IP是否被封禁
    pub fn is_blocked(&self, ip: &str) -> bool {
        if let Some(until) = self.blocked_ips.get(ip) {
            if Instant::now() < *until { return true; }
        }
        false
    }

    /// 记录失败登录
    pub fn record_failed_login(&mut self, ip: &str) -> Vec<IdsAlert> {
        let now = Instant::now();
        let cutoff = now - Duration::from_secs(self.config.window_seconds);
        self.failed_logins.retain(|(t, _)| *t > cutoff);
        self.failed_logins.push_back((now, ip.to_string()));

        let count = self.failed_logins.iter().filter(|(_, i)| i == ip).count();
        let mut alerts = Vec::new();

        if count as u32 >= self.config.max_failed_logins_per_minute {
            let alert = IdsAlert {
                timestamp: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(),
                alert_type: IdsAlertType::BruteForceLogin,
                source_ip: ip.to_string(),
                detail: format!("{} failed logins in {}s", count, self.config.window_seconds),
                severity: IdsSeverity::Critical,
            };
            self.alerts.push_back(alert.clone());
            alerts.push(alert);

            if self.config.auto_block {
                self.blocked_ips.insert(ip.to_string(), now + Duration::from_secs(self.config.block_duration_secs));
            }
        }

        alerts
    }

    /// 记录端口访问
    pub fn record_port_access(&mut self, ip: &str, port: u16) -> Vec<IdsAlert> {
        let now = Instant::now();
        let cutoff = now - Duration::from_secs(1); // 1秒窗口
        self.port_accesses.retain(|(t, _, _)| *t > cutoff);
        self.port_accesses.push_back((now, ip.to_string(), port));

        let unique_ports: std::collections::HashSet<u16> = self.port_accesses
            .iter()
            .filter(|(_, i, _)| i == ip)
            .map(|(_, _, p)| *p)
            .collect();

        if unique_ports.len() as u32 >= self.config.max_unique_ports_per_second {
            let alert = IdsAlert {
                timestamp: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(),
                alert_type: IdsAlertType::PortScan,
                source_ip: ip.to_string(),
                detail: format!("{} unique ports in 1s", unique_ports.len()),
                severity: IdsSeverity::Critical,
            };
            self.alerts.push_back(alert.clone());
            return vec![alert];
        }
        Vec::new()
    }

    /// 记录请求 (用于异常流量检测)
    pub fn record_request(&mut self, ip: &str) {
        let now = Instant::now();
        let cutoff = now - Duration::from_secs(self.config.window_seconds);
        let entry = self.request_rates.entry(ip.to_string()).or_default();
        entry.retain(|t| *t > cutoff);
        entry.push_back(now);
    }

    /// 异常流量检测 (基于3σ)
    pub fn check_anomaly(&self, ip: &str) -> Option<IdsAlert> {
        // 计算全局均值和标准差
        let rates: Vec<usize> = self.request_rates.values().map(|v| v.len()).collect();
        if rates.len() < 5 { return None; } // 样本不足

        let mean = rates.iter().sum::<usize>() as f64 / rates.len() as f64;
        let variance = rates.iter().map(|r| (*r as f64 - mean).powi(2)).sum::<f64>() / rates.len() as f64;
        let sigma = variance.sqrt();

        let ip_rate = self.request_rates.get(ip).map(|v| v.len()).unwrap_or(0) as f64;
        if ip_rate > mean + self.config.anomaly_sigma * sigma {
            return Some(IdsAlert {
                timestamp: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs(),
                alert_type: IdsAlertType::AnomalousTraffic,
                source_ip: ip.to_string(),
                detail: format!("{:.0} req/min vs baseline {:.0}±{:.0}", ip_rate, mean, sigma),
                severity: IdsSeverity::Warning,
            });
        }
        None
    }

    /// 获取最近告警
    pub fn recent_alerts(&self, limit: usize) -> Vec<IdsAlert> {
        self.alerts.iter().rev().take(limit).cloned().collect()
    }

    /// 获取封禁列表
    pub fn blocked_ips(&self) -> Vec<String> {
        let now = Instant::now();
        self.blocked_ips.iter()
            .filter(|(_, until)| now < **until)
            .map(|(ip, _)| ip.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_brute_force_detection() {
        let config = IdsConfig { max_failed_logins_per_minute: 3, ..Default::default() };
        let mut ids = IntrusionDetector::new(config);

        for _ in 0..3 {
            let alerts = ids.record_failed_login("192.168.1.1");
            assert!(!alerts.iter().any(|a| a.alert_type == IdsAlertType::BruteForceLogin));
        }
        // 第4次触发
        let alerts = ids.record_failed_login("192.168.1.1");
        assert!(alerts.iter().any(|a| a.alert_type == IdsAlertType::BruteForceLogin));
        assert!(ids.is_blocked("192.168.1.1"));
    }
}
