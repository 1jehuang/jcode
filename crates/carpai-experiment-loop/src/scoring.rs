//! # 评分引擎
//!
//! 封装 `carpai-micro-ci` 作为实验循环的评分器。
//! 支持六种评分模式：
//! - `cargo-check`：编译错误/警告计数
//! - `cargo-clippy`：clippy 警告计数
//! - `cargo-test`：测试通过率
//! - `custom-command`：自定义命令
//! - `frontend-visual`：浏览器页面健康度检查 (P1)
//! - `full-stack`：后端编译 + 前端视觉联合评分 (P2)
//!
//! 每种模式返回一个标量分值，供决策引擎比较。

use crate::frontend_scorer::{FrontendScoreConfig, FrontendScorer};
use crate::program::{ScoreType, ScoringRule};
use carpai_micro_ci::{CiConfig, MicroCi};
use tracing::warn;

/// 评分结果
#[derive(Debug, Clone, serde::Serialize)]
pub struct ScoreResult {
    /// 类型标签
    pub score_type: String,
    /// 度量指标名
    pub metric: String,
    /// 分值（越小越好或越大越好，取决于 direction）
    pub value: f64,
    /// 原始详细数据
    pub details: ScoreDetails,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ScoreDetails {
    /// 错误数
    pub errors: usize,
    /// 警告数
    pub warnings: usize,
    /// 总问题数
    pub total_issues: usize,
    /// 耗时（毫秒）
    pub time_ms: u64,
    /// 是否通过
    pub passed: bool,
    /// P1: 前端视觉评分配分值
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frontend_score: Option<f64>,
    /// P1: 前端健康页面数
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frontend_healthy_pages: Option<usize>,
    /// P2: 视觉回归差异百分比
    #[serde(skip_serializing_if = "Option::is_none")]
    pub regression_diff_pct: Option<f64>,
}

/// 评分器
#[derive(Clone)]
pub struct Scorer {
    rule: ScoringRule,
}

impl Scorer {
    pub fn new(rule: ScoringRule) -> Self {
        Self { rule }
    }

    /// 对当前工作区执行评分
    pub async fn score(&self, workspace_root: &str) -> anyhow::Result<ScoreResult> {
        match &self.rule.score_type {
            ScoreType::CargoCheck | ScoreType::CargoClippy => {
                self.score_via_micro_ci(workspace_root).await
            }
            ScoreType::CargoTest => {
                self.score_via_cargo_test(workspace_root).await
            }
            ScoreType::CustomCommand => {
                let cmd = self
                    .rule
                    .command
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("Custom command not specified in scoring rule"))?;
                self.score_via_custom_command(workspace_root, cmd).await
            }
            ScoreType::FrontendVisual => {
                self.score_via_frontend().await
            }
            ScoreType::FullStack => {
                self.score_via_full_stack(workspace_root).await
            }
        }
    }

    // ===== P1: 前端视觉评分 =====

    /// 通过浏览器访问前端页面评分
    async fn score_via_frontend(&self) -> anyhow::Result<ScoreResult> {
        let base_url = self
            .rule
            .command
            .clone()
            .unwrap_or_else(|| String::from("http://localhost:3000"));

        let config = FrontendScoreConfig {
            base_url,
            enable_regression: self.rule.enable_regression,
            ..Default::default()
        };

        let scorer = FrontendScorer::new(config);
        let summary = scorer.score_frontend().await?;

        // P2: 如果启用回归对比
        let regression_diff = if self.rule.enable_regression {
            match scorer.regression_check().await {
                Ok(diff) => Some(diff),
                Err(e) => {
                    warn!("  Regression check failed: {}", e);
                    None
                }
            }
        } else {
            None
        };

        Ok(ScoreResult {
            score_type: "frontend-visual".to_string(),
            metric: self.rule.metric.clone(),
            value: summary.score_value,
            details: ScoreDetails {
                errors: summary.total_pages - summary.healthy_pages,
                warnings: summary.total_console_errors,
                total_issues: summary.total_console_errors,
                time_ms: summary.total_time_ms,
                passed: summary.healthy_pages == summary.total_pages,
                frontend_score: Some(summary.score_value),
                frontend_healthy_pages: Some(summary.healthy_pages),
                regression_diff_pct: regression_diff,
            },
        })
    }

    // ===== P2: 全栈联合评分 =====

    /// 后端编译检查 + 前端视觉评分（并行）
    async fn score_via_full_stack(&self, workspace_root: &str) -> anyhow::Result<ScoreResult> {
        // 并行执行后端编译检查和前端页面检查
        let backend_fut = self.score_via_micro_ci(workspace_root);
        let frontend_fut = self.score_via_frontend();

        let (backend_result, frontend_result) =
            tokio::join!(backend_fut, frontend_fut);

        let backend = backend_result?;
        let frontend = frontend_result.unwrap_or_else(|e| {
            warn!("  [FullStack] Frontend check failed: {}", e);
            ScoreResult {
                score_type: "frontend-visual".into(),
                metric: "page_health".into(),
                value: 999.0, // 惩罚值
                details: ScoreDetails {
                    errors: 1,
                    warnings: 0,
                    total_issues: 1,
                    time_ms: 0,
                    passed: false,
                    frontend_score: Some(999.0),
                    frontend_healthy_pages: Some(0),
                    regression_diff_pct: None,
                },
            }
        });

        // 联合分值 = 后端分值 + 前端分值 × 0.5（后端权重更高）
        let combined_value = backend.value + frontend.value * 0.5;

        let combined_passed = backend.details.passed && frontend.details.passed;

        Ok(ScoreResult {
            score_type: "full-stack".to_string(),
            metric: format!("compiled+rendered"),
            value: combined_value,
            details: ScoreDetails {
                errors: backend.details.errors + frontend.details.errors,
                warnings: backend.details.warnings + frontend.details.warnings,
                total_issues: backend.details.total_issues + frontend.details.total_issues,
                time_ms: backend.details.time_ms + frontend.details.time_ms,
                passed: combined_passed,
                frontend_score: Some(frontend.value),
                frontend_healthy_pages: Some(
                    frontend.details.frontend_healthy_pages.unwrap_or(0)
                ),
                regression_diff_pct: frontend.details.regression_diff_pct,
            },
        })
    }

    /// 通过 micro-ci 评分（cargo check / clippy）
    async fn score_via_micro_ci(&self, workspace_root: &str) -> anyhow::Result<ScoreResult> {
        let config = CiConfig {
            workspace_root: workspace_root.to_string(),
            fail_on_warning: false,
            parallel: true,
            ..Default::default()
        };

        let ci = MicroCi::new(config);
        let report = ci.run().await;

        let details = ScoreDetails {
            errors: report.stats.errors,
            warnings: report.stats.warnings,
            total_issues: report.stats.total_issues,
            time_ms: report.stats.total_time_ms,
            passed: report.passed,
            frontend_score: None,
            frontend_healthy_pages: None,
            regression_diff_pct: None,
        };

        // 分值 = 错误数 × 10 + 警告数（加权强调错误）
        let value = (details.errors as f64 * 10.0) + (details.warnings as f64);

        Ok(ScoreResult {
            score_type: format!("{:?}", self.rule.score_type),
            metric: self.rule.metric.clone(),
            value,
            details,
        })
    }

    /// 通过 cargo test 评分
    async fn score_via_cargo_test(&self, workspace_root: &str) -> anyhow::Result<ScoreResult> {
        let output = tokio::process::Command::new("cargo")
            .args(["test", "--no-fail-fast", "--quiet"])
            .current_dir(workspace_root)
            .output()
            .await?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let combined = format!("{}{}", stdout, stderr);

        // 解析测试结果
        let passed = parse_test_passed(&combined);
        let failed = parse_test_failed(&combined);
        let total = passed + failed;
        // 分值 = 通过率（0.0 ~ 1.0）
        let value = if total > 0 {
            passed as f64 / total as f64
        } else {
            0.0
        };

        Ok(ScoreResult {
            score_type: "cargo-test".to_string(),
            metric: "test_pass_rate".to_string(),
            value,
            details: ScoreDetails {
                errors: failed,
                warnings: 0,
                total_issues: total,
                time_ms: 0,
                passed: failed == 0,
                frontend_score: None,
                frontend_healthy_pages: None,
                regression_diff_pct: None,
            },
        })
    }

    /// 通过自定义命令评分
    async fn score_via_custom_command(
        &self,
        workspace_root: &str,
        command: &str,
    ) -> anyhow::Result<ScoreResult> {
        let output = if cfg!(target_os = "windows") {
            tokio::process::Command::new("powershell")
                .args(["-Command", command])
                .current_dir(workspace_root)
                .output()
                .await?
        } else {
            tokio::process::Command::new("sh")
                .args(["-c", command])
                .current_dir(workspace_root)
                .output()
                .await?
        };

        let stdout = String::from_utf8_lossy(&output.stdout);
        // 尝试将 stdout 解析为数值
        let value = stdout
            .trim()
            .parse::<f64>()
            .unwrap_or_else(|_| if output.status.success() { 0.0 } else { 1.0 });

        Ok(ScoreResult {
            score_type: "custom-command".to_string(),
            metric: self.rule.metric.clone(),
            value,
            details: ScoreDetails {
                errors: if output.status.success() { 0 } else { 1 },
                warnings: 0,
                total_issues: 1,
                time_ms: 0,
                passed: output.status.success(),
                frontend_score: None,
                frontend_healthy_pages: None,
                regression_diff_pct: None,
            },
        })
    }
}

/// 解析 cargo test 输出中的通过数
fn parse_test_passed(output: &str) -> usize {
    for line in output.lines() {
        if line.contains("passed") {
            if let Some(rest) = line.split("passed;").next() {
                let parts: Vec<&str> = rest.split_whitespace().collect();
                for part in parts {
                    if let Ok(n) = part.parse::<usize>() {
                        return n;
                    }
                }
            }
        }
    }
    0
}

/// 解析 cargo test 输出中的失败数
fn parse_test_failed(output: &str) -> usize {
    for line in output.lines() {
        if line.contains("failed") {
            let parts: Vec<&str> = line.split_whitespace().collect();
            for part in parts {
                if let Ok(n) = part.parse::<usize>() {
                    return n;
                }
            }
        }
    }
    0
}
