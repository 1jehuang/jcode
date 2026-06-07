//! # 实验看门狗 — 超时+自动控制
//!
//! P1: 检测长时间运行的操作，自动 kill/retry/降级。
//! 防止 Agent 卡死导致实验资源耗尽。
//!
//! 使用 interior mutability (Cell/RefCell) 以支持 &self 方法，
//! 避免与 ExperimentLoop::run() 中的其他 self 借用冲突。

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::timeout;

/// 看门狗配置
#[derive(Debug, Clone)]
pub struct WatchdogConfig {
    pub agent_timeout_secs: u64,
    pub score_timeout_secs: u64,
    pub iteration_timeout_secs: u64,
    pub max_consecutive_timeouts: usize,
    pub retry_on_timeout: usize,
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

/// 实验看门狗（interior mutability 版）
pub struct ExperimentWatchdog {
    config: WatchdogConfig,
    cancel_flag: Arc<AtomicBool>,
    consecutive_timeouts: Cell<usize>,
    state: RefCell<WatchdogState>,
    total_timeouts: Cell<usize>,
    total_retries: Cell<usize>,
}

impl ExperimentWatchdog {
    pub fn new(config: WatchdogConfig) -> Self {
        Self {
            config,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            consecutive_timeouts: Cell::new(0),
            state: RefCell::new(WatchdogState::Normal),
            total_timeouts: Cell::new(0),
            total_retries: Cell::new(0),
        }
    }

    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancel_flag.clone()
    }

    pub fn state(&self) -> WatchdogState {
        self.state.borrow().clone()
    }

    pub fn total_timeouts(&self) -> usize {
        self.total_timeouts.get()
    }

    pub fn total_retries(&self) -> usize {
        self.total_retries.get()
    }

    /// 执行带 Agent 超时的异步操作（&self — interior mutability）
    pub async fn guard_agent<F, T>(
        &self,
        source: &str,
        f: F,
    ) -> Result<T, WatchdogError>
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
                self.consecutive_timeouts.set(0);
                *self.state.borrow_mut() = WatchdogState::Normal;
                Ok(result)
            }
            Ok(Err(e)) => Err(WatchdogError::Inner(e)),
            Err(_elapsed) => self.handle_timeout(source).await,
        }
    }

    /// 执行带评分超时的异步操作（&self — interior mutability）
    pub async fn guard_score<F, T>(
        &self,
        source: &str,
        f: F,
    ) -> Result<T, WatchdogError>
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
            Err(_elapsed) => self.handle_timeout(source).await,
        }
    }

    /// 超时处理
    async fn handle_timeout<T>(&self, source: &str) -> Result<T, WatchdogError> {
        let tt = self.total_timeouts.get() + 1;
        self.total_timeouts.set(tt);
        let ct = self.consecutive_timeouts.get() + 1;
        self.consecutive_timeouts.set(ct);

        tracing::warn!(
            "Watchdog: timeout in {} (#{}/{} consecutive)",
            source,
            ct,
            self.config.max_consecutive_timeouts
        );

        if ct >= self.config.max_consecutive_timeouts {
            self.cancel_flag.store(true, Ordering::Relaxed);
            *self.state.borrow_mut() = WatchdogState::Terminated {
                reason: format!(
                    "{} consecutive timeouts exceeded limit {}",
                    ct,
                    self.config.max_consecutive_timeouts,
                ),
            };
            tracing::error!("Watchdog: experiment terminated");
            Err(WatchdogError::Terminated)
        } else if ct >= self.config.max_consecutive_timeouts.saturating_sub(1) {
            *self.state.borrow_mut() = WatchdogState::Degraded {
                reason: String::from("near max consecutive timeout limit"),
            };
            Err(WatchdogError::Timeout {
                source: source.to_string(),
                retry: true,
            })
        } else {
            *self.state.borrow_mut() = WatchdogState::TimeoutWarning {
                source: source.to_string(),
            };
            Err(WatchdogError::Timeout {
                source: source.to_string(),
                retry: true,
            })
        }
    }

    pub fn reset_timeouts(&self) {
        self.consecutive_timeouts.set(0);
        *self.state.borrow_mut() = WatchdogState::Normal;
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
        assert_eq!(wd.state(), WatchdogState::Normal);
    }
}
