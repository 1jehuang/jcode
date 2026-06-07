//! # 测试驱动 Agent 编码 (TDD Agent)
//!
//! 基于 CLI-Anything Phase 4-5 理念：Agent 在生成代码前先生成测试计划，
//! 然后以 TEST.md 为合约驱动实现。
//!
//! ## 流程
//!
//! ```text
//! ┌─────────────┐     ┌──────────────┐     ┌──────────────┐
//! │ TEST.md     │ ──► │ 实现代码     │ ──► │ 运行测试     │
//! │ (测试计划)   │     │ (满足测试)   │     │ (验证通过?)  │
//! └─────────────┘     └──────────────┘     └──────┬───────┘
//!                                                  │
//!                                          ┌───────▼───────┐
//!                                          │  通过? → KEEP  │
//!                                          │  失败? → FIX   │
//!                                          └───────────────┘
//! ```
//!
//! ## TEST.md 格式
//!
//! ```markdown
//! # 测试计划: <功能名>
//!
//! ## 测试目标
//! - 验证 X 功能正确性
//!
//! ## 测试用例
//!
//! ### TC01: 基本功能
//! - 输入: `input_value`
//! - 预期输出: `expected_value`
//! - 类型: unit
//!
//! ### TC02: 边界条件
//! - 输入: `edge_case`
//! - 预期输出: `edge_result`
//! - 类型: unit
//!
//! ## 实现合约
//! - 文件: src/lib.rs
//! - 函数签名: `fn my_func(input: &str) -> String`
//! ```

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// TDD 工作模式
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum TddMode {
    /// 仅生成 TEST.md（不写实现代码）
    TestPlanOnly,
    /// 生成 TEST.md + 实现代码
    TestPlanAndImplement,
    /// 完整 TDD 循环（TEST.md → 实现 → 运行测试 → 修复 → 通过）
    FullCycle,
}

/// 测试用例
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestCase {
    /// 用例编号
    pub id: String,
    /// 用例名称
    pub name: String,
    /// 输入（JSON 序列化的值）
    pub input: serde_json::Value,
    /// 预期输出（JSON 序列化的值）
    pub expected_output: serde_json::Value,
    /// 测试类型：unit / integration / e2e / property
    pub test_type: TestType,
    /// 额外描述
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum TestType {
    Unit,
    Integration,
    E2E,
    Property,
}

/// 实现合约 — 代码生成的目标规格
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImplementationContract {
    /// 目标文件
    pub file_path: String,
    /// 函数/类型签名
    pub signature: String,
    /// 实现描述
    pub description: String,
    /// 依赖的模块
    #[serde(default)]
    pub dependencies: Vec<String>,
    /// 不可修改的现有代码区域
    #[serde(default)]
    pub protected_regions: Vec<String>,
}

/// 测试计划（对应 TEST.md）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestPlan {
    /// 功能名称
    pub feature_name: String,
    /// 测试目标
    pub objectives: Vec<String>,
    /// 测试用例列表
    pub test_cases: Vec<TestCase>,
    /// 实现合约
    pub implementation: ImplementationContract,
    /// 测试框架（cargo test / pytest / jest）
    pub test_framework: String,
}

/// TDD 迭代结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TddIterationResult {
    /// 迭代序号
    pub iteration: usize,
    /// 测试计划版本
    pub test_plan_version: usize,
    /// 测试结果：通过数
    pub tests_passed: usize,
    /// 测试结果：失败数
    pub tests_failed: usize,
    /// 测试结果：总用例数
    pub tests_total: usize,
    /// 失败的测试详情
    #[serde(default)]
    pub failures: Vec<String>,
    /// 测试通过率（0.0 ~ 1.0）
    pub pass_rate: f64,
    /// 是否所有测试通过
    pub all_passed: bool,
}

/// 测试驱动 Agent
pub struct TddAgent {
    /// 工作模式
    #[allow(dead_code)]
    mode: TddMode,
    /// 工作区根目录
    workspace_root: PathBuf,
    /// 测试框架
    test_framework: String,
}

impl TddAgent {
    pub fn new(mode: TddMode, workspace_root: PathBuf) -> Self {
        Self {
            mode,
            workspace_root,
            test_framework: "cargo test".to_string(),
        }
    }

    /// 设置测试框架
    pub fn with_test_framework(mut self, framework: &str) -> Self {
        self.test_framework = framework.to_string();
        self
    }

    /// 生成 TEST.md 文件
    ///
    /// 将测试计划渲染为 Markdown 并写入 `{workspace}/TEST.md`
    pub fn write_test_plan(&self, plan: &TestPlan) -> anyhow::Result<PathBuf> {
        let content = self.render_test_plan_md(plan);
        let path = self.workspace_root.join("TEST.md");
        std::fs::write(&path, &content)?;
        tracing::info!("TDD Agent: wrote TEST.md at {}", path.display());
        Ok(path)
    }

    /// 运行测试并返回结果
    ///
    /// 使用配置的测试框架（默认 `cargo test`）运行测试，
    /// 解析输出中的通过/失败计数。
    pub async fn run_tests(&self) -> anyhow::Result<TddIterationResult> {
        tracing::info!("TDD Agent: running tests via '{}'", self.test_framework);

        let output = if cfg!(target_os = "windows") {
            tokio::process::Command::new("powershell")
                .args(["-Command", &self.test_framework])
                .current_dir(&self.workspace_root)
                .output()
                .await?
        } else {
            tokio::process::Command::new("sh")
                .args(["-c", &self.test_framework])
                .current_dir(&self.workspace_root)
                .output()
                .await?
        };

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let combined = format!("{}{}", stdout, stderr);

        let (passed, failed) = parse_test_results(&combined);

        let total = passed + failed;
        let pass_rate = if total > 0 {
            passed as f64 / total as f64
        } else {
            0.0
        };

        let failures = if failed > 0 {
            extract_failure_messages(&combined)
        } else {
            Vec::new()
        };

        Ok(TddIterationResult {
            iteration: 0,
            test_plan_version: 1,
            tests_passed: passed,
            tests_failed: failed,
            tests_total: total,
            failures,
            pass_rate,
            all_passed: failed == 0,
        })
    }

    /// 执行完整 TDD 循环
    ///
    /// 流程:
    /// 1. 写入 TEST.md
    /// 2. (由外部 Agent) 根据 TEST.md 生成实现代码
    /// 3. 运行测试
    /// 4. 如果不通过 → 返回失败信息供 Agent 修复
    /// 5. 直到通过或达到最大迭代次数
    pub async fn execute_full_cycle(
        &self,
        plan: &TestPlan,
        max_fix_iterations: usize,
    ) -> anyhow::Result<Vec<TddIterationResult>> {
        let mut results = Vec::new();

        // Step 1: 写入 TEST.md
        let test_plan_path = self.write_test_plan(plan)?;
        tracing::info!(
            "TDD cycle started. TEST.md at {}",
            test_plan_path.display()
        );

        // Step 2-5: 运行测试并收集结果
        // (实际实现代码由外部 Agent 负责，本方法只负责测试执行和反馈)
        for i in 1..=max_fix_iterations {
            let mut result = self.run_tests().await?;
            result.iteration = i;
            results.push(result.clone());

            if result.all_passed {
                tracing::info!("TDD cycle: all tests passed after {} iterations", i);
                break;
            }

            tracing::warn!(
                "TDD cycle: iteration {} — {} failed tests. Needs fix.",
                i,
                result.tests_failed
            );
        }

        Ok(results)
    }

    // ============ 内部 ============

    /// 渲染 TEST.md 内容
    fn render_test_plan_md(&self, plan: &TestPlan) -> String {
        let mut md = String::new();

        md.push_str(&format!("# 测试计划: {}\n\n", plan.feature_name));
        md.push_str("> 由 TDD Agent 自动生成\n\n");

        // 测试目标
        md.push_str("## 测试目标\n\n");
        for obj in &plan.objectives {
            md.push_str(&format!("- {}\n", obj));
        }
        md.push('\n');

        // 测试用例
        md.push_str("## 测试用例\n\n");
        for tc in &plan.test_cases {
            md.push_str(&format!("### {}: {}\n\n", tc.id, tc.name));
            md.push_str(&format!(
                "- **输入**: `{}`\n",
                serde_json::to_string_pretty(&tc.input).unwrap_or_default()
            ));
            md.push_str(&format!(
                "- **预期输出**: `{}`\n",
                serde_json::to_string_pretty(&tc.expected_output).unwrap_or_default()
            ));
            md.push_str(&format!(
                "- **类型**: {:?}\n",
                tc.test_type
            ));
            if let Some(ref desc) = tc.description {
                md.push_str(&format!("- **说明**: {}\n", desc));
            }
            md.push('\n');
        }

        // 实现合约
        md.push_str("## 实现合约\n\n");
        md.push_str(&format!(
            "- **文件**: `{}`\n",
            plan.implementation.file_path
        ));
        md.push_str(&format!(
            "- **签名**: `{}`\n",
            plan.implementation.signature
        ));
        md.push_str(&format!(
            "- **描述**: {}\n",
            plan.implementation.description
        ));
        if !plan.implementation.dependencies.is_empty() {
            md.push_str(&format!(
                "- **依赖**: {}\n",
                plan.implementation.dependencies.join(", ")
            ));
        }

        md.push_str(&format!(
            "\n## 测试框架\n\n`{}`\n",
            plan.test_framework
        ));

        md
    }
}

/// 解析 cargo test 输出中的通过/失败计数
fn parse_test_results(output: &str) -> (usize, usize) {
    let mut passed = 0;
    let mut failed = 0;

    for line in output.lines() {
        let line_lower = line.to_lowercase();
        if line_lower.contains("test result:") {
            // cargo test 输出格式: "test result: ok. 5 passed; 0 failed; 0 ignored"
            for part in line.split(';') {
                let trimmed = part.trim();
                if trimmed.contains("passed") {
                    if let Some(n) = extract_number(trimmed) {
                        passed += n;
                    }
                } else if trimmed.contains("failed") {
                    if let Some(n) = extract_number(trimmed) {
                        failed += n;
                    }
                }
            }
        }
    }

    // 如果 cargo test 输出中没有显式的 test result 行，检查退出状态
    if passed == 0 && failed == 0 {
        // 尝试检查是否是 Rust 测试输出
        for line in output.lines() {
            if line.starts_with("test ") && line.contains("... ok") {
                passed += 1;
            } else if line.starts_with("test ") && line.contains("... FAILED") {
                failed += 1;
            }
        }
    }

    (passed, failed)
}

/// 从测试输出行中提取数字
fn extract_number(text: &str) -> Option<usize> {
    text.split_whitespace()
        .filter_map(|w| w.parse::<usize>().ok())
        .next()
}

/// 从测试输出中提取失败信息
fn extract_failure_messages(output: &str) -> Vec<String> {
    let mut failures = Vec::new();
    let mut in_failure = false;

    for line in output.lines() {
        if line.contains("FAILED") || line.contains("failures:") {
            in_failure = true;
        }
        if in_failure && !line.trim().is_empty() {
            failures.push(line.trim().to_string());
        }
    }

    failures
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_cargo_test_output() {
        let output = "test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured";
        let (passed, failed) = parse_test_results(output);
        assert_eq!(passed, 5);
        assert_eq!(failed, 0);
    }

    #[test]
    fn test_parse_cargo_test_output_with_failures() {
        let output = "test result: FAILED. 3 passed; 2 failed; 0 ignored";
        let (passed, failed) = parse_test_results(output);
        assert_eq!(passed, 3);
        assert_eq!(failed, 2);
    }

    #[test]
    fn test_parse_individual_test_lines() {
        let output = "test test_foo ... ok\ntest test_bar ... FAILED\ntest test_baz ... ok";
        let (passed, failed) = parse_test_results(output);
        assert_eq!(passed, 2);
        assert_eq!(failed, 1);
    }

    #[test]
    fn test_render_test_plan_md() {
        let agent = TddAgent::new(TddMode::FullCycle, PathBuf::from("."));
        let plan = TestPlan {
            feature_name: "String Reverser".to_string(),
            objectives: vec!["验证 reverse 函数正确反转字符串".to_string()],
            test_cases: vec![
                TestCase {
                    id: "TC01".to_string(),
                    name: "基本反转".to_string(),
                    input: serde_json::json!("hello"),
                    expected_output: serde_json::json!("olleh"),
                    test_type: TestType::Unit,
                    description: None,
                },
                TestCase {
                    id: "TC02".to_string(),
                    name: "空字符串".to_string(),
                    input: serde_json::json!(""),
                    expected_output: serde_json::json!(""),
                    test_type: TestType::Unit,
                    description: Some("边界条件测试".to_string()),
                },
            ],
            implementation: ImplementationContract {
                file_path: "src/lib.rs".to_string(),
                signature: "fn reverse(s: &str) -> String".to_string(),
                description: "反转输入字符串并返回".to_string(),
                dependencies: Vec::new(),
                protected_regions: Vec::new(),
            },
            test_framework: "cargo test".to_string(),
        };

        let md = agent.render_test_plan_md(&plan);
        assert!(md.contains("# 测试计划: String Reverser"));
        assert!(md.contains("### TC01: 基本反转"));
        assert!(md.contains("TC02: 空字符串"));
        assert!(md.contains("fn reverse(s: &str) -> String"));
        assert!(md.contains("`cargo test`"));
    }
}
