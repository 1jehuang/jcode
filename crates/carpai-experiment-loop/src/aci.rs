//! # Agent-Computer Interface (ACI) — P3 抽象层
//!
//! 借鉴 Agent-S 的 ACI 概念和 Webwright 的 "Code > Clicks" 范式。
//! 将计算机交互抽象为统一接口，支持浏览器/终端/桌面多后端。
//!
//! ## 设计原则
//!
//! 1. **Code > Clicks**: 模型写可执行代码，不预测坐标
//! 2. **Gated Self-Check**: 每步执行后自动检查（语法→结果）
//! 3. **Backend Agnostic**: Browser/CLI/Desktop 共用同一 trait
//! 4. **Replayable**: 代码产出可重复执行
//!
//! ## 架构
//!
//! ```
//! ExperimentLoop Agent
//!        │
//!        ▼
//! ┌─────────────────┐
//! │   AciInterface   │ ← trait (统一接口)
//! │   (agent.py)     │
//! ├─────────────────┤
//! │  AciBackend      │ ← 后端实现
//! │  ├─ Browser      │ ← Playwright 代码生成
//! │  ├─ Terminal     │ ← Bash 命令
//! │  └─ Desktop      │ ← 系统操作
//! └─────────────────┘
//!        │
//!        ▼
//!   Gated Self-Check (focused_edit.rs)
//!   语法检查 → 执行 → 结果自检
//! ```

use std::path::PathBuf;

// ═══════════════════════════════════════════════════════════════
// AciBackend — 后端类型
// ═══════════════════════════════════════════════════════════════

/// 支持的 ACI 后端类型
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AciBackendType {
    /// Playwright 浏览器代码生成（Webwright 模式）
    Browser,
    /// Shell/Bash 命令（终端模式）
    Terminal,
    /// 桌面操作（xdotool/keyboard 等）
    Desktop,
    /// 自定义后端
    Custom(String),
}

// ═══════════════════════════════════════════════════════════════
// AciCommand — 统一的 ACI 命令
// ═══════════════════════════════════════════════════════════════

/// 统一的 ACI 命令描述
///
/// 借鉴 Webwright: 模型输出的是 **代码**，不是坐标。
/// 代码可以被语法检查 → 执行 → 结果自检。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AciCommand {
    /// 命令类型
    pub backend: AciBackendType,
    /// 命令名称（如 "navigate", "click", "run_test")
    pub action: String,
    /// 可执行代码片段（Playwright 代码 / bash 命令）
    pub code: String,
    /// 操作目标（URL/选择器/文件路径）
    pub target: String,
    /// 期望结果描述（供自检使用）
    pub expected_result: String,
    /// 超时（秒）
    pub timeout_secs: u64,
}

/// ACI 命令执行结果
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AciResult {
    /// 是否成功
    pub success: bool,
    /// 输出/截图/日志
    pub output: String,
    /// 耗时（毫秒）
    pub duration_ms: u64,
    /// 错误信息
    pub error: Option<String>,
    /// 自检是否通过
    pub self_check_passed: bool,
}

// ═══════════════════════════════════════════════════════════════
// GatedSelfCheck — 门控自检 (Webwright 模式)
// ═══════════════════════════════════════════════════════════════

/// 门控自检配置
#[derive(Debug, Clone)]
pub struct GatedSelfCheck {
    /// 是否在执行前做语法检查
    pub syntax_check: bool,
    /// 语法检查命令（如 python -c "ast.parse(code)"）
    pub syntax_check_cmd: String,
    /// 是否在执行后做结果检查
    pub result_check: bool,
    /// 最大重试次数
    pub max_retries: usize,
    /// 结果验证规则（正则）
    pub expected_patterns: Vec<String>,
    /// 禁止出现的结果模式（正则）
    pub forbidden_patterns: Vec<String>,
}

impl Default for GatedSelfCheck {
    fn default() -> Self {
        Self {
            syntax_check: true,
            syntax_check_cmd: "python -c \"ast.parse(open('{file}').read())\""
                .to_string(),
            result_check: true,
            max_retries: 2,
            expected_patterns: vec![],
            forbidden_patterns: vec![
                "Error".into(),
                "Traceback".into(),
                "Exception".into(),
            ],
        }
    }
}

impl GatedSelfCheck {
    /// 检查代码语法
    ///
    /// 对 Playwright 生成代码，先做 Python AST 解析确认语法正确。
    /// 借鉴 Webwright: `python -c "ast.parse(code)"`
    pub fn check_syntax(&self, code: &str) -> Result<(), String> {
        use std::process::Command;

        // 写入临时文件避免 shell 转义问题
        let tmp_dir = std::env::temp_dir().join(".carpai-aci");
        let _ = std::fs::create_dir_all(&tmp_dir);
        let tmp_file = tmp_dir.join(format!("syntax_check_{}.py", uuid::Uuid::new_v4()));
        let _ = std::fs::write(&tmp_file, code);

        // 直接调 python 而非通过 shell 包装，避免 Windows 引号问题
        let output = Command::new("python")
            .args(["-c",
                &format!("import ast; ast.parse(open(r'{}').read()); print('OK')",
                    tmp_file.to_string_lossy()
                )
            ])
            .output();

        let _ = std::fs::remove_file(&tmp_file);

        match output {
            Ok(out) if out.status.success() => Ok(()),
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                Err(format!("Syntax check failed: {}", stderr.trim()))
            }
            Err(e) => Err(format!("Syntax check error: {}", e)),
        }
    }

    /// 检查执行结果是否符合预期
    pub fn check_result(&self, output: &str) -> bool {
        // 禁止模式必须不出现
        for pattern in &self.forbidden_patterns {
            if output.contains(pattern.as_str()) {
                return false;
            }
        }

        // 如果设定了期望模式，至少有一个匹配
        if !self.expected_patterns.is_empty() {
            return self
                .expected_patterns
                .iter()
                .any(|p| output.contains(p.as_str()));
        }

        true
    }

    /// 带门控的执行循环
    ///
    /// ```
    /// for retry in 0..max_retries:
    ///     check_syntax(code)   → FAIL? fix & retry
    ///     execute(code)        → check_result(output)
    ///         PASS? done
    ///         FAIL? fix & retry
    /// ```
    pub fn gated_execute(
        &self,
        code: &str,
        execute_fn: impl Fn(&str) -> Result<String, String>,
    ) -> Result<AciResult, String> {
        let start = std::time::Instant::now();

        // Step 1: 语法检查
        if self.syntax_check {
            self.check_syntax(code)?;
        }

        // Step 2: 执行 + 自检（最多重试 max_retries 次）
        let mut last_output = String::new();
        for attempt in 0..=self.max_retries {
            match execute_fn(code) {
                Ok(output) => {
                    last_output = output;
                    let check_passed = if self.result_check {
                        self.check_result(&last_output)
                    } else {
                        true
                    };

                    if check_passed {
                        return Ok(AciResult {
                            success: true,
                            output: last_output,
                            duration_ms: start.elapsed().as_millis() as u64,
                            error: None,
                            self_check_passed: true,
                        });
                    }

                    if attempt < self.max_retries {
                        // 结果不符合预期，留给调用方修复代码后重试
                        continue;
                    }
                }
                Err(e) => {
                    last_output = e.clone();
                    if attempt < self.max_retries {
                        // 执行失败，留给调用方修复代码后重试
                        continue;
                    }
                    return Err(e);
                }
            }
        }

        // 重试耗尽
        Ok(AciResult {
            success: false,
            output: last_output,
            duration_ms: start.elapsed().as_millis() as u64,
            error: Some("Self-check failed after max retries".into()),
            self_check_passed: false,
        })
    }
}

// ═══════════════════════════════════════════════════════════════
// AciSnippets — 预定义代码模板
// ═══════════════════════════════════════════════════════════════

/// 预定义 Playwright 代码片段模板
pub mod playwright_snippets {
    /// 导航到 URL
    pub const NAVIGATE: &str = r#"
from playwright.sync_api import sync_playwright
with sync_playwright() as p:
    browser = p.chromium.launch(headless=True)
    page = browser.new_page()
    page.goto("{url}", timeout={timeout})
    print(page.content())
    browser.close()
"#;

    /// 截图
    pub const SCREENSHOT: &str = r#"
from playwright.sync_api import sync_playwright
with sync_playwright() as p:
    browser = p.chromium.launch(headless=True)
    page = browser.new_page()
    page.goto("{url}", timeout={timeout})
    page.screenshot(path="{output_path}")
    print("OK")
    browser.close()
"#;

    /// 点击元素 + 截图
    pub const CLICK_AND_CAPTURE: &str = r#"
from playwright.sync_api import sync_playwright
with sync_playwright() as p:
    browser = p.chromium.launch(headless=True)
    page = browser.new_page()
    page.goto("{url}", timeout={timeout})
    page.click("{selector}")
    page.wait_for_timeout(1000)
    page.screenshot(path="{output_path}")
    print(page.content()[:500])
    browser.close()
"#;
}

// ═══════════════════════════════════════════════════════════════
// AciConfig — 全局 ACI 配置
// ═══════════════════════════════════════════════════════════════

/// 全局 ACI 配置
#[derive(Debug, Clone)]
pub struct AciConfig {
    /// 启用的后端列表
    pub backends: Vec<AciBackendType>,
    /// Playwright 安装路径
    pub playwright_path: Option<PathBuf>,
    /// 默认超时（秒）
    pub default_timeout_secs: u64,
    /// 门控自检
    pub gated_check: GatedSelfCheck,
}

impl Default for AciConfig {
    fn default() -> Self {
        Self {
            backends: vec![AciBackendType::Browser, AciBackendType::Terminal],
            playwright_path: None,
            default_timeout_secs: 30,
            gated_check: GatedSelfCheck::default(),
        }
    }
}

/// ACI 引擎（供 ExperimentLoop 使用）
pub struct AciEngine {
    config: AciConfig,
}

impl AciEngine {
    pub fn new(config: AciConfig) -> Self {
        Self { config }
    }

    /// 执行 ACI 命令（带门控自检）
    pub fn execute(&self, command: &AciCommand) -> Result<AciResult, String> {
        match command.backend {
            AciBackendType::Browser => self.execute_browser(command),
            AciBackendType::Terminal => self.execute_terminal(command),
            AciBackendType::Desktop | AciBackendType::Custom(_) => {
                Err(format!(
                    "Backend {:?} not yet implemented",
                    command.backend
                ))
            }
        }
    }

    fn execute_browser(&self, cmd: &AciCommand) -> Result<AciResult, String> {
        let start = std::time::Instant::now();

        // 语法检查
        if self.config.gated_check.syntax_check {
            self.config.gated_check.check_syntax(&cmd.code)?;
        }

        // 写入临时文件执行
        let tmp_dir = std::env::temp_dir().join(".carpai-aci");
        let _ = std::fs::create_dir_all(&tmp_dir);
        let tmp_file = tmp_dir
            .join(format!("aci_browser_{}.py", uuid::Uuid::new_v4()));
        let _ = std::fs::write(&tmp_file, &cmd.code);

        let output = std::process::Command::new("python")
            .arg(&tmp_file)
            .output();

        let _ = std::fs::remove_file(&tmp_file);

        match output {
            Ok(out) => {
                let stdout = String::from_utf8_lossy(&out.stdout).to_string();
                let stderr = String::from_utf8_lossy(&out.stderr).to_string();
                let combined = format!("{}{}", stdout, stderr);

                let check_passed = if self.config.gated_check.result_check {
                    self.config.gated_check.check_result(&combined)
                } else {
                    out.status.success()
                };

                Ok(AciResult {
                    success: out.status.success() && check_passed,
                    output: combined,
                    duration_ms: start.elapsed().as_millis() as u64,
                    error: if !out.status.success() {
                        Some(format!("exit code: {:?}", out.status.code()))
                    } else {
                        None
                    },
                    self_check_passed: check_passed,
                })
            }
            Err(e) => Err(format!("Browser execution failed: {}", e)),
        }
    }

    fn execute_terminal(&self, cmd: &AciCommand) -> Result<AciResult, String> {
        let start = std::time::Instant::now();
        let output = if cfg!(target_os = "windows") {
            std::process::Command::new("cmd")
                .args(["/C", &cmd.code])
                .output()
        } else {
            std::process::Command::new("sh")
                .args(["-c", &cmd.code])
                .output()
        };

        match output {
            Ok(out) => {
                let stdout = String::from_utf8_lossy(&out.stdout).to_string();
                let stderr = String::from_utf8_lossy(&out.stderr).to_string();
                let combined = format!("{}{}", stdout, stderr);

                let check_passed = if self.config.gated_check.result_check {
                    self.config.gated_check.check_result(&combined)
                } else {
                    out.status.success()
                };

                Ok(AciResult {
                    success: out.status.success(),
                    output: combined,
                    duration_ms: start.elapsed().as_millis() as u64,
                    error: if !out.status.success() {
                        Some(format!("exit code: {:?}", out.status.code()))
                    } else {
                        None
                    },
                    self_check_passed: check_passed,
                })
            }
            Err(e) => Err(format!("Terminal execution failed: {}", e)),
        }
    }
}

#[cfg(test)]
mod tests_aci {
    use super::*;

    /// 检查 Python 是否可用
    fn has_python() -> bool {
        std::process::Command::new("python")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    #[test]
    fn test_syntax_check_valid_code() {
        if !has_python() {
            eprintln!("SKIP: Python not available");
            return;
        }
        let gate = GatedSelfCheck::default();
        let result = gate.check_syntax("print('hello')\n");
        assert!(result.is_ok());
    }

    #[test]
    fn test_syntax_check_invalid_code() {
        if !has_python() {
            eprintln!("SKIP: Python not available");
            return;
        }
        let gate = GatedSelfCheck::default();
        let result = gate.check_syntax("print 'hello'\n"); // Missing ()
        assert!(result.is_err());
    }

    #[test]
    fn test_result_check_forbidden() {
        let gate = GatedSelfCheck::default();
        assert!(!gate.check_result("Error: something went wrong"));
        assert!(gate.check_result("All tests passed"));
    }

    #[test]
    fn test_result_check_expected() {
        let gate = GatedSelfCheck {
            expected_patterns: vec!["SUCCESS".into()],
            ..Default::default()
        };
        assert!(gate.check_result("Operation completed: SUCCESS"));
        assert!(!gate.check_result("Operation failed: ERROR"));
    }

    #[test]
    fn test_playwright_snippets_contain_code() {
        assert!(playwright_snippets::NAVIGATE.contains("playwright"));
        assert!(playwright_snippets::SCREENSHOT.contains("screenshot"));
        assert!(playwright_snippets::CLICK_AND_CAPTURE.contains("click"));
    }

    #[test]
    fn test_aci_engine_default_config() {
        let engine = AciEngine::new(AciConfig::default());
        let result = engine.execute(&AciCommand {
            backend: AciBackendType::Terminal,
            action: "echo".into(),
            code: "echo hello".into(),
            target: "".into(),
            expected_result: "hello".into(),
            timeout_secs: 5,
        });
        assert!(result.is_ok());
        let r = result.unwrap();
        assert!(r.success);
        assert!(r.output.contains("hello"));
    }

    #[test]
    fn test_gated_execute_syntax_fail() {
        let gate = GatedSelfCheck::default();
        let result = gate.gated_execute("print 'hello'\n", |_code| {
            Ok("should not reach execution".into())
        });
        assert!(result.is_err());
    }
}
