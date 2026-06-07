//! # 异步审批门控
//!
//! P1: Plan完成 → 人工批准 → Agent方可执行代码变更。
//! 支持 Interactive/Headless/Timeout 三种模式。

use anyhow::Result;
use std::io::{self, BufRead, Write};
use std::time::Duration;
use tokio::time;
use tracing::{info, warn};

use crate::program::ProgramSpec;

/// 审批模式
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ApprovalMode {
    /// 交互式：等待stdin输入 y/n
    Interactive,
    /// 无头模式：自动批准（CI环境）
    Headless,
    /// 超时模式：N秒内无输入则自动拒绝
    Timeout { seconds: u64 },
}

impl Default for ApprovalMode {
    fn default() -> Self {
        Self::Headless
    }
}

/// 审批结果
#[derive(Debug, Clone, PartialEq)]
pub enum ApprovalResult {
    /// 批准
    Approved,
    /// 拒绝
    Rejected { reason: String },
    /// 超时（仅Timeout模式）
    TimedOut,
}

/// 审批门控配置
#[derive(Debug, Clone)]
pub struct ApprovalGateConfig {
    /// 审批模式
    pub mode: ApprovalMode,
    /// 是否启用审批
    pub enabled: bool,
    /// 最大重试次数（被拒绝后的重新请求）
    pub max_retries: usize,
}

impl Default for ApprovalGateConfig {
    fn default() -> Self {
        Self {
            mode: ApprovalMode::Headless,
            enabled: false,
            max_retries: 2,
        }
    }
}

/// 异步审批门控
pub struct ApprovalGate {
    config: ApprovalGateConfig,
}

impl ApprovalGate {
    pub fn new(config: ApprovalGateConfig) -> Self {
        Self { config }
    }

    pub fn enabled(&self) -> bool {
        self.config.enabled
    }

    /// 请求人工审批
    ///
    /// 展示变更上下文（需求/文件/Red Flag），等待批准。
    pub async fn request_approval(
        &self,
        change_desc: &str,
        files: &[String],
        spec: &ProgramSpec,
    ) -> Result<ApprovalResult> {
        if !self.config.enabled {
            return Ok(ApprovalResult::Approved);
        }

        match self.config.mode {
            ApprovalMode::Headless => Ok(ApprovalResult::Approved),
            ApprovalMode::Interactive => self.interactive_approval(change_desc, files, spec),
            ApprovalMode::Timeout { seconds } => {
                self.timeout_approval(change_desc, files, spec, seconds)
                    .await
            }
        }
    }

    /// 带重试的审批循环
    pub async fn request_with_retry(
        &self,
        change_desc: &str,
        files: &[String],
        spec: &ProgramSpec,
    ) -> Result<ApprovalResult> {
        for attempt in 0..=self.config.max_retries {
            let result = self
                .request_approval(
                    &format!(
                        "{}{}",
                        change_desc,
                        if attempt > 0 {
                            format!(" (retry {}/{})", attempt, self.config.max_retries)
                        } else {
                            String::new()
                        }
                    ),
                    files,
                    spec,
                )
                .await?;

            match &result {
                ApprovalResult::Approved => return Ok(result),
                ApprovalResult::Rejected { reason } => {
                    warn!(
                        "  Approval rejected (attempt {}): {}",
                        attempt + 1,
                        reason
                    );
                    if attempt == self.config.max_retries {
                        return Ok(result);
                    }
                }
                ApprovalResult::TimedOut => {
                    warn!("  Approval timed out (attempt {})", attempt + 1);
                    if attempt == self.config.max_retries {
                        return Ok(result);
                    }
                }
            }
        }

        Ok(ApprovalResult::Rejected {
            reason: String::from("max retries exceeded"),
        })
    }

    /// 交互式审批（同步 stdin）
    fn interactive_approval(
        &self,
        change_desc: &str,
        files: &[String],
        spec: &ProgramSpec,
    ) -> Result<ApprovalResult> {
        self.print_approval_context(change_desc, files, spec);

        let stdin = io::stdin();
        let mut stdout = io::stdout();
        let mut input = String::new();
        let mut reader = stdin.lock();

        for _attempt in 0..3 {
            print!("  [Approve? y/n]: ");
            let _ = stdout.flush();

            input.clear();
            reader.read_line(&mut input)?;
            let trimmed = input.trim().to_lowercase();

            if trimmed == "y" || trimmed == "yes" {
                info!("  Approval: GRANTED");
                return Ok(ApprovalResult::Approved);
            }
            if trimmed == "n" || trimmed == "no" {
                info!("  Approval: DENIED");
                return Ok(ApprovalResult::Rejected {
                    reason: String::from("user declined"),
                });
            }
            println!("  Invalid input. Enter 'y' or 'n'.");
        }

        Ok(ApprovalResult::Rejected {
            reason: String::from("invalid input after 3 attempts"),
        })
    }

    /// 超时审批（异步）
    async fn timeout_approval(
        &self,
        change_desc: &str,
        files: &[String],
        spec: &ProgramSpec,
        seconds: u64,
    ) -> Result<ApprovalResult> {
        self.print_approval_context(change_desc, files, spec);

        let dur = Duration::from_secs(seconds);
        info!(
            "  Waiting {}s for approval (auto-reject on timeout)...",
            seconds
        );

        let result = time::timeout(dur, self.read_stdin_line()).await;

        match result {
            Ok(Ok(line)) => {
                let trimmed = line.trim().to_lowercase();
                if trimmed == "y" || trimmed == "yes" {
                    info!("  Approval: GRANTED");
                    Ok(ApprovalResult::Approved)
                } else {
                    info!("  Approval: DENIED");
                    Ok(ApprovalResult::Rejected {
                        reason: String::from("user declined"),
                    })
                }
            }
            Ok(Err(e)) => Err(e),
            Err(_elapsed) => {
                info!("  Approval: TIMED OUT");
                Ok(ApprovalResult::TimedOut)
            }
        }
    }

    fn print_approval_context(
        &self,
        change_desc: &str,
        files: &[String],
        spec: &ProgramSpec,
    ) {
        let nl = '\n';
        info!(
            "{}======= APPROVAL GATE ======={nl}\
             Experiment: {}{nl}\
             Goals: {:?}{nl}\
             Change: {}{nl}\
             Files: {:?}{nl}\
             ==============================",
            nl, spec.title, spec.goals, change_desc, files
        );
    }

    async fn read_stdin_line(&self) -> Result<String> {
        tokio::task::spawn_blocking(|| {
            let mut line = String::new();
            io::stdin().lock().read_line(&mut line)?;
            Ok(line)
        })
        .await?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_approval_mode_default() {
        let mode = ApprovalMode::default();
        assert_eq!(mode, ApprovalMode::Headless);
    }

    #[test]
    fn test_approval_gate_default_disabled() {
        let gate = ApprovalGate::new(ApprovalGateConfig::default());
        assert!(!gate.enabled());
    }

    #[test]
    fn test_approval_gate_enabled() {
        let gate = ApprovalGate::new(ApprovalGateConfig {
            enabled: true,
            ..Default::default()
        });
        assert!(gate.enabled());
    }
}
