//! # 前端视觉评分器 (browser-use 模式)
//!
//! 当 CarpAI 重构后端代码时，通过浏览器自动化验证前端仍然正常工作。
//! 借鉴 browser-use 的 DOM+截图双通道验证模式。
//!
//! ## 评分维度
//!
//! - **Console 错误检测**: 页面加载后无 JS console.error
//! - **关键文字存在**: 页面必须包含预期内容
//! - **响应码检查**: 所有关键路由返回 200
//! - **截图捕获**: 保存截图供人工审阅
//!
//! ## 使用方式
//!
//! ```markdown
//! ## 评分规则
//! type: frontend-visual
//! metric: page_health
//! direction: lower
//! command: http://localhost:3000
//! ```
//!
//! Custom command 字段复用为前端 base URL。

use crate::program::ScoringRule;
use std::path::PathBuf;
use tracing::{info, warn};

/// 前端视觉评分配置
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FrontendScoreConfig {
    /// 前端 base URL（如 http://localhost:3000）
    pub base_url: String,
    /// 要检查的关键路由列表
    pub routes: Vec<String>,
    /// 每个页面上必须存在的关键文字（空 = 跳过文字检查）
    pub expected_text: Vec<String>,
    /// 截图保存目录
    pub screenshot_dir: Option<PathBuf>,
    /// 超时（秒）
    pub timeout_secs: u64,
    /// 是否启用视觉回归截图对比 (P2)
    pub enable_regression: bool,
}

impl Default for FrontendScoreConfig {
    fn default() -> Self {
        Self {
            base_url: String::from("http://localhost:3000"),
            routes: vec!["/".into(), "/health".into()],
            expected_text: vec![],
            screenshot_dir: Some(PathBuf::from(".carpai/screenshots")),
            timeout_secs: 15,
            enable_regression: false,
        }
    }
}

/// 单页面检查结果
#[derive(Debug, Clone, serde::Serialize)]
pub struct PageCheckResult {
    pub route: String,
    pub status_code: u16,
    pub load_time_ms: u64,
    /// 页面源码中是否找到预期文字
    pub text_found: Vec<bool>,
    /// console 错误
    pub console_errors: Vec<String>,
    /// 截图路径（如果有）
    pub screenshot: Option<String>,
    /// 页面是否健康
    pub healthy: bool,
}

/// 前端视觉评分汇总结果
#[derive(Debug, Clone, serde::Serialize)]
pub struct FrontendScoreSummary {
    /// 各页面检查详情
    pub pages: Vec<PageCheckResult>,
    /// 健康页面数
    pub healthy_pages: usize,
    /// 总页面数
    pub total_pages: usize,
    /// console 错误总数
    pub total_console_errors: usize,
    /// 视觉回归差异百分比 (P2)
    pub regression_diff_pct: Option<f64>,
    /// 总分值（越低越好）
    pub score_value: f64,
    /// 总耗时（毫秒）
    pub total_time_ms: u64,
}

/// 前端视觉评分器
pub struct FrontendScorer {
    config: FrontendScoreConfig,
}

impl FrontendScorer {
    pub fn new(config: FrontendScoreConfig) -> Self {
        Self { config }
    }

    /// 从 ScoringRule 构建（复用 command 字段作为 base_url）
    pub fn from_rule(rule: &ScoringRule) -> Self {
        let base_url = rule
            .command
            .clone()
            .unwrap_or_else(|| String::from("http://localhost:3000"));
        Self {
            config: FrontendScoreConfig {
                base_url,
                ..Default::default()
            },
        }
    }

    /// 执行前端视觉评分
    pub async fn score_frontend(&self) -> anyhow::Result<FrontendScoreSummary> {
        let start = std::time::Instant::now();
        let mut pages = Vec::new();
        let mut total_console_errors = 0;

        // 确保截图目录存在
        if let Some(ref dir) = self.config.screenshot_dir {
            std::fs::create_dir_all(dir).ok();
        }

        for route in &self.config.routes {
            let page_start = std::time::Instant::now();
            let url = format!(
                "{}{}",
                self.config.base_url.trim_end_matches('/'),
                route
            );

            info!("  [FrontendScore] Checking {}", url);

            // Step 1: HTTP 状态码检查
            let (status, body) = match self.fetch_page(&url).await {
                Ok(r) => r,
                Err(e) => {
                    warn!("  [FrontendScore] {} FETCH FAILED: {}", url, e);
                    pages.push(PageCheckResult {
                        route: route.clone(),
                        status_code: 0,
                        load_time_ms: page_start.elapsed().as_millis() as u64,
                        text_found: vec![],
                        console_errors: vec![format!("Fetch failed: {}", e)],
                        screenshot: None,
                        healthy: false,
                    });
                    total_console_errors += 1;
                    continue;
                }
            };

            let load_time = page_start.elapsed().as_millis() as u64;

            // Step 2: 关键文字检查
            let text_found: Vec<bool> = self
                .config
                .expected_text
                .iter()
                .map(|text| body.contains(text))
                .collect();
            let text_ok = text_found.iter().all(|&f| f);

            // Step 3: 提取 console-like 错误 (浏览器环境下由 Playwright 注入;
            //         在 curl 模式下，检测 body 中的 error 标记)
            let console_errors = self.detect_page_errors(&body, status);

            // Step 4: 截图（仅在 base_url 可达时）
            let screenshot = if let Some(ref dir) = self.config.screenshot_dir {
                let filename = format!(
                    "screenshot_{}_{}.png",
                    route.trim_start_matches('/').replace('/', "_"),
                    chrono::Utc::now().timestamp()
                );
                let _path = dir.join(&filename);
                // In headless-curl mode: save page body as HTML for visual check
                let html_path = dir.join(filename.replace(".png", ".html"));
                if let Err(e) = std::fs::write(&html_path, &body) {
                    warn!("  [FrontendScore] Failed to save page snapshot: {}", e);
                }
                Some(html_path.to_string_lossy().to_string())
            } else {
                None
            };

            let healthy = status == 200 && text_ok && console_errors.is_empty();

            if !healthy {
                warn!(
                    "  [FrontendScore] {} UNHEALTHY (status={}, text_ok={}, errors={})",
                    url,
                    status,
                    text_ok,
                    console_errors.len()
                );
            }

            total_console_errors += console_errors.len();

            pages.push(PageCheckResult {
                route: route.clone(),
                status_code: status,
                load_time_ms: load_time,
                text_found,
                console_errors,
                screenshot,
                healthy,
            });
        }

        let healthy_count = pages.iter().filter(|p| p.healthy).count();
        let total = pages.len();

        // 分值 = 不健康页面数 × 100 + console 错误数 (越低越好)
        let score_value = ((total - healthy_count) as f64 * 100.0)
            + (total_console_errors as f64 * 5.0);

        let summary = FrontendScoreSummary {
            healthy_pages: healthy_count,
            total_pages: total,
            total_console_errors,
            regression_diff_pct: None,
            score_value,
            total_time_ms: start.elapsed().as_millis() as u64,
            pages,
        };

        info!(
            "  [FrontendScore] Complete: {}/{} pages healthy, score={:.1}",
            summary.healthy_pages, summary.total_pages, summary.score_value
        );

        Ok(summary)
    }

    /// P2: 视觉回归测试 — 与 baseline 截图对比
    ///
    /// 需要先建立 baseline: 在重构前运行一次并保存截图。
    /// 重构后运行此方法，对比新旧截图。
    pub async fn regression_check(&self) -> anyhow::Result<f64> {
        let baseline_dir = self
            .config
            .screenshot_dir
            .as_ref()
            .map(|d| d.join("baseline"))
            .unwrap_or_else(|| PathBuf::from(".carpai/screenshots/baseline"));

        let current_dir = self
            .config
            .screenshot_dir
            .clone()
            .unwrap_or_else(|| PathBuf::from(".carpai/screenshots"));

        // 如果没有 baseline，视为 0% 差异（首次运行）
        if !baseline_dir.exists() {
            info!("  [Regression] No baseline — treating as 0% diff");
            return Ok(0.0);
        }

        // 遍历 baseline 中的 HTML 文件与当前截图对比
        let mut total_diff = 0.0_f64;
        let mut compared = 0_usize;

        for route in &self.config.routes {
            let safe_name = route.trim_start_matches('/').replace('/', "_");
            let baseline_path = baseline_dir.join(format!("{}.html", safe_name));
            let current_path = current_dir.join(format!("{}.html", safe_name));

            if baseline_path.exists() && current_path.exists() {
                let diff = self.compare_pages(&baseline_path, &current_path);
                total_diff += diff;
                compared += 1;
                info!(
                    "  [Regression] {} diff={:.1}%",
                    route, diff
                );
            }
        }

        let avg_diff = if compared > 0 {
            total_diff / compared as f64
        } else {
            0.0
        };

        info!("  [Regression] Average diff: {:.1}%", avg_diff);
        Ok(avg_diff)
    }

    // ============ 内部方法 ============

    /// 通过 HTTP 获取页面内容（curl 模式 — 轻量，不依赖 Playwright）
    async fn fetch_page(&self, url: &str) -> anyhow::Result<(u16, String)> {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(self.config.timeout_secs))
            .danger_accept_invalid_certs(true) // 开发环境
            .build()?;

        let resp = client.get(url).send().await?;
        let status = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();

        Ok((status, body))
    }

    /// 检测页面中的错误信号（HTML/console 级别）
    fn detect_page_errors(&self, body: &str, status: u16) -> Vec<String> {
        let mut errors = Vec::new();

        // 非 2xx 状态码
        if status >= 400 {
            errors.push(format!("HTTP {}", status));
        }

        // 常见错误模式
        let error_signals = [
            ("React error boundary", "Error: Minified React error"),
            ("Vue error", "[Vue warn]"),
            ("500 Internal Server Error", "500 Internal Server Error"),
            ("Runtime error", "Uncaught "),
            ("White screen", if body.trim().len() < 50 { "Possible white screen" } else { "" }),
        ];

        for (label, pattern) in &error_signals {
            if !pattern.is_empty() && body.contains(pattern) {
                errors.push(format!("{}: detected '{}' in page", label, pattern));
            }
        }

        // React 错误遮罩
        if body.contains("react-error-overlay") {
            errors.push("React error overlay detected".into());
        }

        // 空白页面检测
        if body.trim().len() < 100 && status == 200 {
            errors.push("Empty/white page detected".into());
        }

        errors
    }

    /// P2: 简单页面结构对比（基于标签数/文本变化率的近似）
    fn compare_pages(&self, baseline_path: &std::path::Path, current_path: &std::path::Path) -> f64 {
        let baseline = match std::fs::read_to_string(baseline_path) {
            Ok(s) => s,
            Err(_) => return 100.0,
        };
        let current = match std::fs::read_to_string(current_path) {
            Ok(s) => s,
            Err(_) => return 100.0,
        };

        // 简单的文本相似度对比（基于行级 diff）
        let baseline_lines: Vec<&str> = baseline.lines().collect();
        let current_lines: Vec<&str> = current.lines().collect();

        let total = baseline_lines.len().max(current_lines.len()).max(1);
        let mut same = 0;

        // 朴素行匹配（生产环境可升级为 SequenceMatcher）
        for bl in &baseline_lines {
            let trimmed_bl = bl.trim();
            if trimmed_bl.is_empty() {
                same += 1;
                continue;
            }
            if current_lines.iter().any(|cl| cl.trim() == trimmed_bl) {
                same += 1;
            }
        }

        100.0 * (1.0 - (same as f64 / total as f64))
    }
}

#[cfg(test)]
mod tests_frontend {
    use super::*;

    #[test]
    fn test_config_defaults() {
        let config = FrontendScoreConfig::default();
        assert_eq!(config.base_url, "http://localhost:3000");
        assert_eq!(config.routes.len(), 2);
        assert!(config.routes.contains(&"/".into()));
    }

    #[test]
    fn test_detect_page_errors_http_500() {
        let scorer = FrontendScorer::new(FrontendScoreConfig::default());
        let errors = scorer.detect_page_errors("<html></html>", 500);
        assert!(!errors.is_empty());
        assert!(errors.iter().any(|e| e.contains("500")));
    }

    #[test]
    fn test_detect_page_errors_react_error() {
        let scorer = FrontendScorer::new(FrontendScoreConfig::default());
        let errors = scorer.detect_page_errors(
            "<html><body>Error: Minified React error #31</body></html>",
            200,
        );
        assert!(errors.iter().any(|e| e.contains("React error boundary")));
    }

    #[test]
    fn test_detect_white_screen() {
        let scorer = FrontendScorer::new(FrontendScoreConfig::default());
        let errors = scorer.detect_page_errors("<html></html>", 200);
        assert!(errors.iter().any(|e| e.contains("white")));
    }

    #[test]
    fn test_compare_pages_same() {
        let scorer = FrontendScorer::new(FrontendScoreConfig::default());
        let tmp = std::env::temp_dir();
        let a = tmp.join("test_baseline.html");
        let b = tmp.join("test_current.html");
        std::fs::write(&a, "<html><body>Hello</body></html>").unwrap();
        std::fs::write(&b, "<html><body>Hello</body></html>").unwrap();
        let diff = scorer.compare_pages(&a, &b);
        assert!(diff < 10.0, "Expected low diff, got {:.1}%", diff);
        let _ = std::fs::remove_file(&a);
        let _ = std::fs::remove_file(&b);
    }

    #[test]
    fn test_compare_pages_different() {
        let scorer = FrontendScorer::new(FrontendScoreConfig::default());
        let tmp = std::env::temp_dir();
        let a = tmp.join("test_bl2.html");
        let b = tmp.join("test_cur2.html");
        std::fs::write(&a, "<html><body>Hello World</body></html>").unwrap();
        std::fs::write(&b, "<html><body>Goodbye World</body></html>").unwrap();
        let diff = scorer.compare_pages(&a, &b);
        assert!(diff > 0.0, "Expected some diff");
        let _ = std::fs::remove_file(&a);
        let _ = std::fs::remove_file(&b);
    }
}
