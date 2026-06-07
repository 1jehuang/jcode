//! # 结果分发通知器
//!
//! 修复 P1→P3 断裂：Plan完成/实验结束 → 自动触发通知分发。
//!
//! ## 通知渠道
//! - Console (默认) — 终端输出
//! - Email — 通过 SMTP 发送邮件
//! - File — 写入文件供外部系统消费
//! - Webhook — HTTP POST 到指定 URL
//!
//! ## 触发时机
//! - `ExperimentLoop` 完成 → `send_plan_complete()`
//! - `Overnight` 结束 → `send_morning_report()`

use crate::program::ProgramSpec;
use crate::report::ExperimentReport;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tracing::{info, warn};

/// 通知配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotifyConfig {
    /// 是否启用通知
    pub enabled: bool,
    /// 通知渠道
    pub channels: Vec<NotifyChannel>,
    /// 邮件收件人列表
    pub email_recipients: Vec<String>,
    /// SMTP 配置（可选）
    pub smtp: Option<SmtpConfig>,
    /// Webhook URL（可选）
    pub webhook_url: Option<String>,
    /// 报告输出目录
    pub report_dir: Option<PathBuf>,
}

impl Default for NotifyConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            channels: vec![NotifyChannel::Console],
            email_recipients: Vec::new(),
            smtp: None,
            webhook_url: None,
            report_dir: Some(PathBuf::from(".carpai/reports")),
        }
    }
}

/// 通知渠道
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum NotifyChannel {
    Console,
    Email,
    File,
    Webhook,
}

/// SMTP 配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmtpConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub from: String,
    pub use_tls: bool,
}

/// 通知结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotifyResult {
    pub channel: NotifyChannel,
    pub success: bool,
    pub message: String,
}

/// 结果分发通知器
pub struct ResultNotifier {
    config: NotifyConfig,
}

impl ResultNotifier {
    pub fn new(config: NotifyConfig) -> Self {
        Self { config }
    }

    /// 实验完成通知
    ///
    /// 当 ExperimentLoop 完成（无论成功/失败/早停）时调用
    pub fn send_plan_complete(
        &self,
        spec: &ProgramSpec,
        report: &ExperimentReport,
    ) -> Vec<NotifyResult> {
        if !self.config.enabled {
            return Vec::new();
        }

        let summary = self.build_completion_summary(spec, report);
        let results = self.dispatch(&summary, "CarpAI Experiment Complete");

        for r in &results {
            info!("  [Notify] {:?}: {}", r.channel, if r.success { "OK" } else { "FAIL" });
        }

        results
    }

    /// Overnight morning report 发送
    ///
    /// Overnight 运行结束后，生成并发送早上报告
    pub fn send_morning_report(
        &self,
        spec: &ProgramSpec,
        report: &ExperimentReport,
    ) -> Vec<NotifyResult> {
        if !self.config.enabled {
            return Vec::new();
        }

        let subject = format!("CarpAI Morning Report: {}", spec.title);
        let body = self.build_morning_report(spec, report);

        // 保存 HTML 报告到文件
        if let Some(ref dir) = self.config.report_dir {
            let _ = std::fs::create_dir_all(dir);
            let html_path = dir.join(format!(
                "morning-report-{}.html",
                chrono::Utc::now().format("%Y%m%d-%H%M")
            ));
            if let Ok(mut f) = std::fs::File::create(&html_path) {
                use std::io::Write;
                let _ = write!(f, "<pre>{}</pre>", body);
                info!("  Morning report saved: {}", html_path.display());
            }
        }

        let results = self.dispatch(&body, &subject);
        for r in &results {
            info!("  [Notify] {:?}: {}", r.channel, if r.success { "OK" } else { "FAIL" });
        }

        results
    }

    // ============ 内部 ============

    /// 构建实验完成摘要
    fn build_completion_summary(
        &self,
        spec: &ProgramSpec,
        report: &ExperimentReport,
    ) -> String {
        let status_icon = match report.status {
            crate::decision::LoopStatus::Continue => "🔄",
            crate::decision::LoopStatus::TargetReached { .. } => "🎯",
            crate::decision::LoopStatus::EarlyStop { .. } => "✋",
            crate::decision::LoopStatus::MaxIterations { .. } => "🏁",
            crate::decision::LoopStatus::Timeout { .. } => "⏰",
        };

        let mut s = String::new();
        s.push_str(&format!("{} Experiment: {}\n\n", status_icon, spec.title));
        s.push_str(&format!("Duration:  {:.1} min\n", report.elapsed_minutes));
        s.push_str(&format!("Iterations: {} (kept={}, discarded={})\n",
            report.total_iterations, report.kept_iterations, report.discarded_iterations));
        s.push_str(&format!("Best score: {:.2}\n", report.best_score));
        if let Some(initial) = report.initial_score {
            s.push_str(&format!("Initial:    {:.2}\n", initial));
        }
        if let Some(imp) = report.improvement {
            if imp > 0.0 {
                s.push_str(&format!("Improvement: +{:.2} 🎉\n", imp));
            } else if imp < 0.0 {
                s.push_str(&format!("Improvement: {:.2}\n", imp));
            }
        }
        s.push_str(&format!("\nStatus: {:?}\n", report.status));
        s.push_str(&format!("Program: {}\n", report.program_summary));

        // 添加 Top 3 改善
        let mut improvements: Vec<_> = report.iterations
            .iter()
            .filter(|r| match r.decision {
                crate::decision::Decision::Keep { improved: true, .. } => true,
                _ => false,
            })
            .collect();
        if !improvements.is_empty() {
            improvements.sort_by(|a, b| {
                let sa = a.score.as_ref().map(|s| s.value).unwrap_or(0.0);
                let sb = b.score.as_ref().map(|s| s.value).unwrap_or(0.0);
                sb.partial_cmp(&sa).unwrap_or(std::cmp::Ordering::Equal)
            });
            s.push_str("\nTop Improvements:\n");
            for (i, r) in improvements.iter().take(3).enumerate() {
                let score_str = r.score.as_ref()
                    .map(|s| format!("{:.2}", s.value))
                    .unwrap_or_else(|| "?".to_string());
                s.push_str(&format!("  {}. [{}] {}\n", i + 1, score_str, r.change_description));
            }
        }

        s
    }

    /// 构建 morning report
    fn build_morning_report(
        &self,
        spec: &ProgramSpec,
        report: &ExperimentReport,
    ) -> String {
        let mut s = String::new();
        s.push_str("═══════════════════════════════════\n");
        s.push_str("  CarpAI Morning Report\n");
        s.push_str("═══════════════════════════════════\n\n");
        s.push_str(&self.build_completion_summary(spec, report));
        s.push_str("\n\nGenerated by CarpAI Experiment Loop\n");
        s.push_str(&chrono::Utc::now().to_rfc2822());
        s
    }

    /// 分发通知到所有渠道
    fn dispatch(&self, body: &str, subject: &str) -> Vec<NotifyResult> {
        let mut results = Vec::new();

        for channel in &self.config.channels {
            let result = match channel {
                NotifyChannel::Console => {
                    info!("══ Notification: {} ══", subject);
                    info!("{}", body);
                    NotifyResult {
                        channel: NotifyChannel::Console,
                        success: true,
                        message: "printed to console".into(),
                    }
                }
                NotifyChannel::Email => {
                    let sent = self.send_email_notification(subject, body);
                    NotifyResult {
                        channel: NotifyChannel::Email,
                        success: sent,
                        message: if sent {
                            format!("sent to {} recipients", self.config.email_recipients.len())
                        } else {
                            "email sending failed".into()
                        },
                    }
                }
                NotifyChannel::File => {
                    match self.save_to_file(subject, body) {
                        Ok(path) => NotifyResult {
                            channel: NotifyChannel::File,
                            success: true,
                            message: format!("saved to {}", path.display()),
                        },
                        Err(e) => NotifyResult {
                            channel: NotifyChannel::File,
                            success: false,
                            message: e.to_string(),
                        },
                    }
                }
                NotifyChannel::Webhook => {
                    let sent = self.send_webhook_notification(subject, body);
                    NotifyResult {
                        channel: NotifyChannel::Webhook,
                        success: sent,
                        message: if sent { "webhook delivered".into() } else { "webhook failed".into() },
                    }
                }
            };
            results.push(result);
        }

        results
    }

    /// 通过 SMTP 发送邮件
    #[cfg(feature = "email")]
    fn send_email_notification(&self, subject: &str, body: &str) -> bool {
        let smtp = match &self.config.smtp {
            Some(s) => s,
            None => {
                info!("  [Email] skipped (no SMTP config)");
                return false;
            }
        };

        if self.config.email_recipients.is_empty() {
            info!("  [Email] skipped (no recipients)");
            return false;
        }

        // 使用 lettre crate 进行 SMTP 发送
        let mut success_count = 0;
        for recipient in &self.config.email_recipients {
            let msg = match lettre::Message::builder()
                .from(smtp.from.parse().unwrap())
                .to(recipient.parse().unwrap())
                .subject(subject)
                .body(body.to_string())
            {
                Ok(m) => m,
                Err(e) => {
                    warn!("  [Email] Failed to build message for {}: {}", recipient, e);
                    continue;
                }
            };

            let mailer = match lettre::transport::smtp::SmtpTransport::relay(&smtp.host) {
                Ok(t) => {
                    if let (Some(u), Some(p)) = (&smtp.username, &smtp.password) {
                        t.credentials(lettre::transport::smtp::authentication::Credentials::new(
                            u.clone(),
                            p.clone(),
                        ))
                        .build()
                    } else {
                        t.build()
                    }
                }
                Err(e) => {
                    warn!("  [Email] Failed to connect to {}: {}", smtp.host, e);
                    return false;
                }
            };

            match mailer.send(&msg) {
                Ok(_) => {
                    info!("  [Email] Sent to {}", recipient);
                    success_count += 1;
                }
                Err(e) => {
                    warn!("  [Email] Failed to send to {}: {}", recipient, e);
                }
            }
        }

        success_count > 0
    }

    /// 通过 SMTP 发送邮件（mock fallback — enable "email" feature for real SMTP）
    #[cfg(not(feature = "email"))]
    fn send_email_notification(&self, subject: &str, body: &str) -> bool {
        let smtp = match &self.config.smtp {
            Some(s) => s,
            None => {
                info!("  [Email] skipped (no SMTP config)");
                return false;
            }
        };

        if self.config.email_recipients.is_empty() {
            info!("  [Email] skipped (no recipients)");
            return false;
        }

        info!(
            "  [Email] Would send '{}' ({} bytes) to {} recipients via {}:{}. \
             Enable feature \"email\" for real SMTP delivery.",
            subject,
            body.len(),
            self.config.email_recipients.len(),
            smtp.host,
            smtp.port,
        );

        // Mock: save to report_dir instead
        let _ = self.save_to_file(&format!("email-{}", subject), body);
        true
    }

    /// 保存报告到文件
    fn save_to_file(&self, subject: &str, body: &str) -> Result<PathBuf, std::io::Error> {
        let dir = self.config.report_dir
            .clone()
            .unwrap_or_else(|| PathBuf::from(".carpai/reports"));
        std::fs::create_dir_all(&dir)?;

        let safe_name = subject
            .replace(' ', "-")
            .replace(':', "")
            .to_lowercase();
        let path = dir.join(format!(
            "{}-{}.txt",
            safe_name,
            chrono::Utc::now().format("%Y%m%d-%H%M%S")
        ));

        std::fs::write(&path, body)?;
        Ok(path)
    }

    /// 发送 Webhook 通知（真实 HTTP POST）
    fn send_webhook_notification(&self, subject: &str, body: &str) -> bool {
        let url = match &self.config.webhook_url {
            Some(u) => u.clone(),
            None => {
                info!("  [Webhook] skipped (no URL)");
                return false;
            }
        };

        let payload = serde_json::json!({
            "type": "carpai-experiment-complete",
            "subject": subject,
            "body": body,
            "timestamp": chrono::Utc::now().to_rfc3339(),
        });

        // Real HTTP POST via reqwest (blocking)
        match reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
        {
            Ok(client) => match client.post(&url).json(&payload).send() {
                Ok(resp) => {
                    let status = resp.status();
                    info!("  [Webhook] POST {} → {}", url, status);
                    status.is_success()
                }
                Err(e) => {
                    warn!("  [Webhook] POST {} failed: {}", url, e);
                    false
                }
            },
            Err(e) => {
                warn!("  [Webhook] Failed to create HTTP client: {}", e);
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decision::LoopStatus;
    use crate::program::{ProgramSpec, ScoringRule, ScoreType, ScoreDirection, StopCondition, TimeBudget};

    fn sample_spec() -> ProgramSpec {
        ProgramSpec {
            title: "Test Experiment".into(),
            goals: vec!["fix all errors".into()],
            editable: vec!["src/**/*.rs".into()],
            untouchable: vec!["Cargo.toml".into()],
            scoring: ScoringRule {
                score_type: ScoreType::CargoCheck,
                metric: "error_count".into(),
                direction: ScoreDirection::Lower,
                command: None,
                enable_frontend: false,
                enable_regression: false,
            },
            stop: StopCondition {
                max_iterations: Some(10),
                target_score: Some(0.0),
                early_stop_rounds: Some(3),
                max_minutes: Some(30),
            },
            budget: TimeBudget {
                per_iteration_seconds: 120,
            },
            iron_laws: Default::default(),
            micro_tasks: Vec::new(),
        }
    }

    #[test]
    fn test_send_plan_complete_console() {
        let notifier = ResultNotifier::new(NotifyConfig::default());
        let spec = sample_spec();
        let report = ExperimentReport::new(&spec, chrono::Utc::now(), Some(5.0));
        let results = notifier.send_plan_complete(&spec, &report);
        assert!(!results.is_empty());
        assert_eq!(results[0].channel, NotifyChannel::Console);
        assert!(results[0].success);
    }

    #[test]
    fn test_notify_disabled() {
        let mut config = NotifyConfig::default();
        config.enabled = false;
        let notifier = ResultNotifier::new(config);
        let spec = sample_spec();
        let report = ExperimentReport::new(&spec, chrono::Utc::now(), None);
        let results = notifier.send_plan_complete(&spec, &report);
        assert!(results.is_empty());
    }

    #[test]
    fn test_save_to_file() {
        let dir = tempfile::TempDir::new().unwrap();
        let mut config = NotifyConfig::default();
        config.report_dir = Some(dir.path().to_path_buf());
        config.channels = vec![NotifyChannel::File];

        let notifier = ResultNotifier::new(config);
        let spec = sample_spec();
        let report = ExperimentReport::new(&spec, chrono::Utc::now(), Some(3.0));
        let results = notifier.send_plan_complete(&spec, &report);
        assert!(results[0].success);
        // Verify file was created
        let files: Vec<_> = std::fs::read_dir(dir.path()).unwrap().flatten().collect();
        assert!(!files.is_empty());
    }
}
