//! # 实验看门狗 — 超时+自动控制
//!
//! P1: 检测长时间运行的操作，自动 kill/retry/降级。
//! 防止 Agent 卡死导致实验资源耗尽。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::timeout;

/// 看门狗配置
#[derive(Debug, Clone)]
pub struct WatchdogConfig {
    /// Agent 单次生成超时（秒）
    pub agent_timeout_secs: u64,
    /// 评分超时（秒）
    pub score_timeout_secs: u64,
    /// 总迭代超时（秒）
    pub iteration_timeout_secs: u64,
    /// 最大连续超时次数（超此数→终止实验）
    pub max_consecutive_timeouts: usize,
    /// 超时后重试次数
    pub retry_on_timeout: usize,
    /// 看门狗启用状态
    pub enabled: bool,
}

impl Default for WatchdogConfig {
    fn default() -> Self {
        Self {
            agent_timeout_secs: 300,
            score_timeout_secs: 120,
            iteration_timeout_secs: 600,
            max_consecutive_timeouts: 3,
            retry_on_timeout: 1,
            enabled: true,
        }
    }
}

/// 看门狗状态
#[derive(Debug, Clone, PartialEq)]
pub enum WatchdogState {
    Normal,
    TimeoutWarning { source: String },
    Degraded { reason: String },
    Terminated { reason: String },
}

/// 实验看门狗
pub struct ExperimentWatchdog {
    config: WatchdogConfig,
    cancel_flag: Arc<AtomicBool>,
    consecutive_timeouts: usize,
    state: WatchdogState,
    total_timeouts: usize,
    total_retries: usize,
}

impl ExperimentWatchdog {
    pub fn new(config: WatchdogConfig) -> Self {
        Self {
            config,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            consecutive_timeouts: 0,
            state: WatchdogState::Normal,
            total_timeouts: 0,
            total_retries: 0,
        }
    }

    /// 获取取消标志（供外部检查是否需要终止）
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancel_flag.clone()
    }

    /// 当前看门狗状态
    pub fn state(&self) -> &WatchdogState {
        &self.state
    }

    /// 总超时次数
    pub fn total_timeouts(&self) -> usize {
        self.total_timeouts
    }

    /// 总重试次数
    pub fn total_retries(&self) -> usize {
        self.total_retries
    }

    /// 执行带 Agent 超时的异步操作
    pub async fn guard_agent<F, T>(&mut self, source: &str, f: F) -> Result<T, WatchdogError>
    where
        F: std::future::Future<Output = Result<T, anyhow::Error>>,
    {
        if !self.config.enabled {
            return f.await.map_err(WatchdogError::Inner);
        }

        if self.cancel_flag.load(Ordering::Relaxed) {
            return Err(WatchdogError::Cancelled);
        }

        let dur = Duration::from_secs(self.config.agent_timeout_secs);
        match timeout(dur, f).await {
            Ok(Ok(result)) => {
                self.consecutive_timeouts = 0;
                self.state = WatchdogState::Normal;
                Ok(result)
            }
            Ok(Err(e)) => Err(WatchdogError::Inner(e)),
            Err(_elapsed) => {
                self.handle_timeout(source).await
            }
        }
    }

    /// 执行带评分超时的异步操作
    pub async fn guard_score<F, T>(&mut self, source: &str, f: F) -> Result<T, WatchdogError>
    where
        F: std::future::Future<Output = Result<T, anyhow::Error>>,
    {
        if !self.config.enabled {
            return f.await.map_err(WatchdogError::Inner);
        }

        let dur = Duration::from_secs(self.config.score_timeout_secs);
        match timeout(dur, f).await {
            Ok(Ok(result)) => Ok(result),
            Ok(Err(e)) => Err(WatchdogError::Inner(e)),
            Err(_elapsed) => {
                self.handle_timeout(source).await
            }
        }
    }

    /// 超时处理：累加计数，超过阈值后降级/终止
    async fn handle_timeout<T>(&mut self, source: &str) -> Result<T, WatchdogError> {
        self.total_timeouts += 1;
        self.consecutive_timeouts += 1;

        tracing::warn!(
            "Watchdog: timeout in {} (#{}/{} consecutive)",
            source,
            self.consecutive_timeouts,
            self.config.max_consecutive_timeouts
        );

        if self.consecutive_timeouts >= self.config.max_consecutive_timeouts {
            self.cancel_flag.store(true, Ordering::Relaxed);
            self.state = WatchdogState::Terminated {
                reason: format!(
                    "{} consecutive timeouts exceeded limit {}",
                    self.consecutive_timeouts,
                    self.config.max_consecutive_timeouts,
                ),
            };
            tracing::error!("Watchdog: experiment terminated");
            Err(WatchdogError::Terminated)
        } else if self.consecutive_timeouts >= self.config.max_consecutive_timeouts - 1 {
            self.state = WatchdogState::Degraded {
                reason: "接近最大连续超时限制".to_string(),
            };
            Err(WatchdogError::Timeout {
                source: source.to_string(),
                retry: true,
            })
        } else {
            self.state = WatchdogState::TimeoutWarning {
                source: source.to_string(),
            };
            Err(WatchdogError::Timeout {
                source: source.to_string(),
                retry: true,
            })
        }
    }

    /// 重置连续超时计数（外部恢复信号）
    pub fn reset_timeouts(&mut self) {
        self.consecutive_timeouts = 0;
        self.state = WatchdogState::Normal;
    }
}

/// 看门狗错误
#[derive(Debug)]
pub enum WatchdogError {
    Timeout { source: String, retry: bool },
    Terminated,
    Cancelled,
    Inner(anyhow::Error),
}

impl std::fmt::Display for WatchdogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Timeout { source, .. } => write!(f, "timeout in {}", source),
            Self::Terminated => f.write_str("watchdog terminated experiment"),
            Self::Cancelled => f.write_str("experiment cancelled"),
            Self::Inner(e) => write!(f, "{}", e),
        }
    }
}

impl std::error::Error for WatchdogError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Inner(e) => Some(e.as_ref()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_watchdog_config_defaults() {
        let cfg = WatchdogConfig::default();
        assert!(cfg.enabled);
        assert_eq!(cfg.max_consecutive_timeouts, 3);
        assert_eq!(cfg.retry_on_timeout, 1);
    }

    #[test]
    fn test_watchdog_creation() {
        let wd = ExperimentWatchdog::new(WatchdogConfig::default());
        assert_eq!(wd.total_timeouts(), 0);
        assert_eq!(wd.state(), &WatchdogState::Normal);
    }
}
