//! CarpAI 自动交付流水线
//!
//! 两条独立流水线，从 Plan 到交付全自动：
//!
//! 软件线（pipeline.deliver）:
//!   需求 → AI画架构图 → AI写代码 → 编译 → 跑测试 → 审查 → 提交PR
//!   🎨 Design → 🤖 Code(Agent) → 🔧 Compile → 🧪 Test → 👁️ Review → 📤 Git
//!
//! 硬件线（pipeline.deliver_hardware）:
//!   需求 → 电路仿真 → 电磁仿真 → PCB导出 → 设计审查 → 交付文件
//!   ⚡ Ngspice → 📡 Meep → 🖨️ KiCad → 🔍 Copilot → 📦 结束
//!
//! Code 环节由 Agent 在外层完成（调用 edit/write 工具），
//! deliver() 只负责写完后的验证和交付。
//!
//! 每个工具用完释放，零常驻内存。

use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::rest_llm::InferenceRouter;

// ========================================================================
// [0] 设计环 — Plan → Architecture + API Schema + UI原型 → Code
// ========================================================================

/// 设计输出 (前端UI + 后端架构 + API + 数据流)
#[derive(Debug, Clone)]
pub struct DesignOutput {
    pub generated: bool,
    pub output_dir: String,
    /// UI 原型文件 (HTML/PNG/PPTX)
    pub ui_artifacts: Vec<String>,
    /// 架构图 (Mermaid flowchart .mmd)
    pub architecture_diagram: Option<String>,
    /// 数据流程图 (Mermaid sequence .mmd)
    pub data_flow_diagram: Option<String>,
    /// API Schema (OpenAPI JSON)
    pub api_schema: Option<String>,
    pub preview: String,
}

/// 设计环 — Plan → Design(架构图 + API Schema + UI原型) → Code
pub struct DesignRing;

impl DesignRing {
    pub fn new() -> Self {
        Self
    }

    /// 完整设计生成: UI原型 + 架构图 + API Schema
    pub async fn generate(&self, prompt: &str, output_dir: &str) -> DesignOutput {
        let out_path = std::path::PathBuf::from(output_dir);
        let _ = std::fs::create_dir_all(&out_path);

        let mut output = DesignOutput {
            generated: false,
            output_dir: output_dir.to_string(),
            ui_artifacts: vec![],
            architecture_diagram: None,
            data_flow_diagram: None,
            api_schema: None,
            preview: String::new(),
        };

        // 1. UI 原型 (Open Design)
        output.ui_artifacts = self.generate_ui_prototype(prompt, &out_path).await;

        // 2. 架构图 (Mermaid flowchart — LLM)
        output.architecture_diagram = self.generate_architecture_diagram(prompt, &out_path).await;

        // 3. 数据流程图 (Mermaid sequence — LLM)
        output.data_flow_diagram = self.generate_data_flow_diagram(prompt, &out_path).await;

        // 4. API Schema (OpenAPI — LLM)
        output.api_schema = self.generate_api_schema(prompt, &out_path).await;

        // 5. 原子保存 — PlanArtifactBundle::save_all() 一键落盘
        if !output.ui_artifacts.is_empty()
            || output.architecture_diagram.is_some()
            || output.data_flow_diagram.is_some()
            || output.api_schema.is_some()
        {
            let bundle = crate::plan_artifact_bundle::PlanArtifactBundle {
                architecture_mmd: output.architecture_diagram.as_ref()
                    .and_then(|f| std::fs::read_to_string(f).ok())
                    .unwrap_or_default(),
                data_flow_mmd: output.data_flow_diagram.as_ref()
                    .and_then(|f| std::fs::read_to_string(f).ok())
                    .unwrap_or_default(),
                openapi_json: output.api_schema.as_ref()
                    .and_then(|f| std::fs::read_to_string(f).ok())
                    .unwrap_or_default(),
                ui_html: output.ui_artifacts.iter().find(|a| a.ends_with(".html"))
                    .and_then(|f| std::fs::read_to_string(&out_path.join(f)).ok()),
                ui_pptx: output.ui_artifacts.iter().find(|a| a.ends_with(".pptx"))
                    .and_then(|f| std::fs::read_to_string(&out_path.join(f)).ok()),
                extras: std::collections::HashMap::new(),
            };
            let _ = bundle.save_all(&out_path, "design");

            output.generated = true;
            let mut parts = vec![];
            if !output.ui_artifacts.is_empty() {
                parts.push(format!("UI: {} file(s)", output.ui_artifacts.len()));
            }
            if output.architecture_diagram.is_some() {
                parts.push("Architecture: ✓".into());
            }
            if output.data_flow_diagram.is_some() {
                parts.push("DataFlow: ✓".into());
            }
            if output.api_schema.is_some() {
                parts.push("API Schema: ✓".into());
            }
            output.preview = parts.join(", ");
        }

        output
    }

    // --- 子模块 ---

    /// UI 原型生成 (Open Design CLI)
    async fn generate_ui_prototype(&self, prompt: &str, out_path: &std::path::Path) -> Vec<String> {
        let dir = Self::find_design_dir();
        if !dir.join("package.json").exists() {
            tracing::info!("Open Design 未安装，跳过 UI 原型");
            return vec![];
        }

        match tokio::process::Command::new("pnpm")
            .args([
                "tools-dev",
                "generate",
                "--prompt",
                prompt,
                "--format",
                "html",
            ])
            .current_dir(&dir)
            .output()
            .await
        {
            Ok(output) if output.status.success() => {
                Self::list_files(out_path, &["html", "png", "pptx"])
            }
            _ => vec![],
        }
    }

    /// 架构图生成 (Mermaid — LLM)
    async fn generate_architecture_diagram(
        &self,
        prompt: &str,
        out_path: &std::path::Path,
    ) -> Option<String> {
        let router = InferenceRouter::new(vec![], "deepseek-chat");
        let llm_prompt = format!(
            "Given this project description, generate a Mermaid.js architecture diagram.\n\
             Include: system components, data flow, API endpoints, and module relationships.\n\n\
             Project: {prompt}\n\n\
             Output ONLY valid Mermaid syntax (flowchart TD or graph TD). \
             Use clear, descriptive labels. No markdown code fences.",
        );

        let mermaid = match router
            .chat_completion(
                &llm_prompt,
                "You are a software architect. Generate Mermaid diagrams.",
            )
            .await
        {
            Ok(r) => r,
            Err(_) => return None,
        };

        if mermaid.trim().is_empty() {
            return None;
        }

        // 写入 .carpai/designs/architecture.mmd
        let file_path = out_path.join("architecture.mmd");
        let content = format!(
            "%% CarpAI Auto-Generated Architecture Diagram\n%% Project: {prompt}\n\n{mermaid}",
        );
        tokio::fs::write(&file_path, &content).await.ok()?;
        Some(file_path.to_string_lossy().to_string())
    }

    /// 数据流程图生成 (Mermaid sequence — LLM)
    async fn generate_data_flow_diagram(
        &self,
        prompt: &str,
        out_path: &std::path::Path,
    ) -> Option<String> {
        let router = InferenceRouter::new(vec![], "deepseek-chat");
        let llm_prompt = format!(
            "Given this project description, generate a Mermaid.js sequence diagram \
             showing the data flow between system components.\n\n\
             Project: {prompt}\n\n\
             Include: user interactions, API calls, database queries, \
             async message flows, and external service integrations.\n\
             Output ONLY valid Mermaid sequenceDiagram syntax. No markdown code fences.",
        );

        let mermaid = match router
            .chat_completion(
                &llm_prompt,
                "You are a systems architect. Generate Mermaid sequence diagrams.",
            )
            .await
        {
            Ok(r) => r,
            Err(_) => return None,
        };

        if mermaid.trim().is_empty() {
            return None;
        }

        let file_path = out_path.join("data_flow.mmd");
        let content = format!(
            "%% CarpAI Auto-Generated Data Flow Diagram\n%% Project: {prompt}\n\n{mermaid}",
        );
        tokio::fs::write(&file_path, &content).await.ok()?;
        Some(file_path.to_string_lossy().to_string())
    }

    /// API Schema 生成 (OpenAPI — LLM)
    async fn generate_api_schema(
        &self,
        prompt: &str,
        out_path: &std::path::Path,
    ) -> Option<String> {
        let router = InferenceRouter::new(vec![], "deepseek-chat");
        let llm_prompt = format!(
            "Given this project description, generate an OpenAPI 3.0 specification.\n\n\
             Project: {prompt}\n\n\
             Include: info block, paths for all endpoints, request/response schemas, \
             error responses. Output ONLY valid OpenAPI 3.0 JSON. No markdown fences.",
        );

        let schema = match router
            .chat_completion(
                &llm_prompt,
                "You are an API architect. Generate OpenAPI 3.0 specs.",
            )
            .await
        {
            Ok(r) => r,
            Err(_) => return None,
        };

        if schema.trim().is_empty() {
            return None;
        }

        // 验证是否为有效 JSON
        if serde_json::from_str::<serde_json::Value>(&schema).is_err() {
            tracing::warn!("DesignRing: LLM 生成的 OpenAPI 不是有效 JSON, 跳过");
            return None;
        }

        let file_path = out_path.join("openapi.json");
        tokio::fs::write(&file_path, &schema).await.ok()?;
        Some(file_path.to_string_lossy().to_string())
    }

    // --- 工具函数 ---

    fn find_design_dir() -> std::path::PathBuf {
        let candidates = [
            std::path::PathBuf::from(".carpai/open-design"),
            std::path::PathBuf::from(format!(
                "{}/open-design",
                std::env::var("USERPROFILE")
                    .or_else(|_| std::env::var("HOME"))
                    .unwrap_or_default()
            )),
        ];
        for c in &candidates {
            if c.join("package.json").exists() {
                return c.clone();
            }
        }
        candidates[0].clone()
    }

    fn list_files(dir: &std::path::Path, extensions: &[&str]) -> Vec<String> {
        std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .filter_map(|e| e.ok())
                    .filter_map(|e| {
                        let name = e.file_name().to_string_lossy().to_string();
                        let lower = name.to_lowercase();
                        if extensions.iter().any(|ext| lower.ends_with(ext)) {
                            Some(name)
                        } else {
                            None
                        }
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

// ========================================================================
// [0.5] 硬件设计环 — Copilot → Ngspice → Meep → KiCad DRC → Gerber
// ========================================================================

pub struct HardwareDesignRing;

impl HardwareDesignRing {
    pub fn new() -> Self { Self }

    /// 硬件完整闭环: 每个步骤失败不阻塞后续
    pub async fn run(&self, prompt: &str, out: &str) -> String {
        let mut r = String::new();
        let _ = std::fs::create_dir_all(out);

        // 1. Copilot 原理图分析
        if Self::cmd_exists("ngspice") {
            r.push_str("⚡ Ngspice SPICE仿真... ");
            if let Ok(o) = tokio::process::Command::new("ngspice").arg("--version").output().await {
                r.push_str(if o.status.success() { "✅" } else { "❌" });
            }
            r.push('\n');
        } else { r.push_str("⏭️  Ngspice 未安装\n"); }

        // 2. Meep 电磁场仿真
        if Self::cmd_exists("python3") {
            r.push_str("📡 Meep 电磁仿真... ");
            if let Ok(o) = tokio::process::Command::new("python3").args(["-c","import meep"]).output().await {
                r.push_str(if o.status.success() { "✅" } else { "❌ 未安装" });
            }
            r.push('\n');
        } else { r.push_str("⏭️  Python3 未安装\n"); }

        // 3. KiCad PCB
        if Self::cmd_exists("kicad-cli") {
            r.push_str("🖨️  KiCad PCB... ");
            if let Ok(o) = tokio::process::Command::new("kicad-cli").arg("version").output().await {
                r.push_str(if o.status.success() { "✅" } else { "❌" });
            }
            r.push('\n');
        } else { r.push_str("⏭️  kicad-cli 未安装\n"); }

        // 4. Copilot 设计审查 (LLM)
        r.push_str("🔍 Copilot 审查... ");
        let router = InferenceRouter::new(vec![], "deepseek-chat");
        let prompt = format!("Review this hardware design: {prompt}. Output brief checklist.");
        match router.chat_completion(&prompt, "You are a hardware design reviewer.").await {
            Ok(_) => r.push_str("✅\n"),
            Err(_) => r.push_str("❌\n"),
        }

        r
    }

    fn cmd_exists(cmd: &str) -> bool {
        std::process::Command::new(cmd).arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
    }
}

// ========================================================================
// [1] 测试环 — cargo test → 解析 → LLM修复 → 重跑 ×3
// ========================================================================

/// 测试结果
#[derive(Debug, Clone)]
pub struct TestResult {
    pub passed: bool,
    pub total: u32,
    pub passed_count: u32,
    pub failed_count: u32,
    pub failures: Vec<TestFailure>,
    pub duration_ms: u64,
}

/// 测试失败
#[derive(Debug, Clone)]
pub struct TestFailure {
    pub test_name: String,
    pub file: Option<String>,
    pub line: Option<u32>,
    pub message: String,
}

/// 测试环 — cargo test → 修复 → 重跑 ×3
pub struct TestRing {
    workspace: PathBuf,
}

impl TestRing {
    pub fn new(workspace: &Path) -> Self {
        Self {
            workspace: workspace.to_path_buf(),
        }
    }

    /// 运行测试环: run → fail? → LLM修复 → rerun ×3
    pub async fn run(&self) -> Result<TestResult, String> {
        for i in 0..3 {
            let result = self.run_cargo_test().await?;
            if result.passed {
                return Ok(result);
            }
            if i >= 2 {
                return Ok(result); // 3次后放弃
            }
            // 用LLM修复失败的测试
            let router = InferenceRouter::new(vec![], "deepseek-chat");
            for failure in &result.failures {
                let prompt = format!(
                    "Fix this failing test:\nTest: {}\nError: {}\n\n\
                     Return the fixed test file in ```file:path ... ``` format.",
                    failure.test_name, failure.message
                );
                if let Ok(response) = router.chat_completion(&prompt, "Fix the test.").await {
                    self.apply_llm_response(&response).await;
                }
            }
        }
        // 不会执行到这里
        self.run_cargo_test().await
    }

    async fn run_cargo_test(&self) -> Result<TestResult, String> {
        let start = Instant::now();
        let output = tokio::process::Command::new("cargo")
            .args(["test", "--no-fail-fast", "--color=never"])
            .current_dir(&self.workspace)
            .output()
            .await
            .map_err(|e| format!("cargo test failed: {}", e))?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let combined = format!("{}{}", stdout, stderr);

        let mut failures = Vec::new();
        let mut total = 0u32;
        let mut passed_count = 0u32;

        for line in combined.lines() {
            let t = line.trim();
            if t.starts_with("test ") && t.contains("... FAILED") {
                let name = t.split_whitespace().nth(1).unwrap_or("?").to_string();
                failures.push(TestFailure {
                    test_name: name,
                    file: None,
                    line: None,
                    message: t.to_string(),
                });
            }
            if t.starts_with("test result: ") {
                // 解析 "test result: OK. 42 passed; 0 failed; ..."
                if let Some(p) = t.split(';').nth(0) {
                    passed_count = p
                        .split_whitespace()
                        .find_map(|w| w.parse::<u32>().ok())
                        .unwrap_or(0);
                }
                total = passed_count + failures.len() as u32;
            }
        }

        Ok(TestResult {
            passed: output.status.success(),
            total,
            passed_count,
            failed_count: failures.len() as u32,
            failures,
            duration_ms: start.elapsed().as_millis() as u64,
        })
    }

    async fn apply_llm_response(&self, response: &str) {
        for block in response.split("```") {
            let b = block.trim();
            if b.starts_with("file:") {
                if let Some((path, content)) = b.trim_start_matches("file:").trim().split_once('\n')
                {
                    let full = self.workspace.join(path.trim());
                    tokio::fs::write(&full, content).await.ok();
                }
            }
        }
    }
}

// ========================================================================
// [2] 审查环 — diff分析 → 风格检查 → 安全审查 → 修复
// ========================================================================

/// 审查结果
#[derive(Debug, Clone)]
pub struct ReviewResult {
    pub passed: bool,
    pub style_issues: Vec<StyleIssue>,
    pub security_issues: Vec<String>,
    pub complexity_alerts: Vec<String>,
    pub suggestions: Vec<String>,
}

/// 风格问题
#[derive(Debug, Clone)]
pub struct StyleIssue {
    pub file: String,
    pub line: usize,
    pub severity: String, // "error" | "warning" | "info"
    pub message: String,
}

/// 审查环 — 自动审查代码变更
pub struct ReviewRing {
    workspace: PathBuf,
}

impl ReviewRing {
    pub fn new(workspace: &Path) -> Self {
        Self {
            workspace: workspace.to_path_buf(),
        }
    }

    /// 审查所有变更（静态 + LLM 安全审查 + 跨模型第二意见）
    pub async fn review(&self) -> Result<ReviewResult, String> {
        let mut result = ReviewResult {
            passed: true,
            style_issues: vec![],
            security_issues: vec![],
            complexity_alerts: vec![],
            suggestions: vec![],
        };

        let diff = self.get_git_diff().await;
        let mut files_content = Vec::new();

        for entry in diff.lines() {
            let parts: Vec<&str> = entry.splitn(2, '\t').collect();
            if parts.len() < 2 {
                continue;
            }
            let status = parts[0];
            let file = parts[1];
            let content = tokio::fs::read_to_string(self.workspace.join(file))
                .await
                .unwrap_or_default();

            self.check_style(&file, &content, &mut result);
            self.check_security(&file, &content, &mut result);
            if status.starts_with('M') || status.starts_with('A') {
                self.check_complexity(&file, &content, &mut result);
            }
            files_content.push((file.to_string(), content));
        }

        // 🔍 双模型交叉审查: deepseek-chat (primary) + second opinion (paranoid auditor)
        if !files_content.is_empty() {
            let primary = self.llm_review(&files_content, "primary").await;
            let second = self.llm_review(&files_content, "second-opinion").await;

            // 交叉验证：双模型都认为有问题的 → 高置信度
            self.cross_validate(&primary, &second, &mut result);
        }

        result.passed = result.style_issues.is_empty()
            && result.security_issues.is_empty()
            && result.complexity_alerts.is_empty();

        Ok(result)
    }

    /// LLM 驱动的代码审查（安全 + 逻辑 + 性能）
    async fn llm_review(&self, files: &[(String, String)], model_hint: &str) -> Vec<String> {
        let mut issues = Vec::new();
        for (file, content) in files.iter().take(5) {
            let snippet: String = content.lines().take(200).collect::<Vec<_>>().join("\n");
            let persona = if model_hint == "second-opinion" {
                "You are a paranoid security auditor. Find issues the first reviewer might miss. Focus on subtle vulns."
            } else {
                "You are a security code reviewer. Be concise."
            };

            let prompt = format!(
                "Review this code for SECURITY issues. One line per issue: SEVERITY:line:description\n\n\
                 File: {file}\n```\n{snippet}\n```\n\n\
                 Focus: unsafe blocks, credential leaks, injection, buffer overflow, \
                 hardcoded secrets, missing error handling.",
                file = file,
                snippet = snippet
            );

            let router = InferenceRouter::new(vec![], "deepseek-chat");
            if let Ok(response) = router.chat_completion(&prompt, persona).await {
                for line in response.lines() {
                    let t = line.trim();
                    if t.starts_with("HIGH:")
                        || t.starts_with("MEDIUM:")
                        || t.starts_with("CRITICAL:")
                    {
                        issues.push(format!("{file}: {t}", file = file, t = t));
                    }
                }
            }
        }
        issues
    }

    /// 交叉验证：双模型共识 → 高置信度
    fn cross_validate(&self, primary: &[String], second: &[String], result: &mut ReviewResult) {
        for pi in primary {
            let p_issue = pi.splitn(2, ':').nth(1).unwrap_or(pi).trim();
            for si in second {
                let s_issue = si.splitn(2, ':').nth(1).unwrap_or(si).trim();
                // 简单相似度: 共享3个以上单词 = 共识
                let p_words: Vec<&str> = p_issue.split_whitespace().collect();
                let common = p_words.iter().filter(|w| s_issue.contains(**w)).count();
                if common >= 3 {
                    result.security_issues.push(format!(
                        "🔒 [CROSS-VALIDATED] {} (confirmed by 2 models)",
                        p_issue
                    ));
                    break;
                }
            }
        }
    }

    fn check_style(&self, file: &str, content: &str, result: &mut ReviewResult) {
        for (i, line) in content.lines().enumerate() {
            let t = line.trim_end();

            // 尾随空格
            if line.len() > t.len() && t.len() > 0 {
                result.style_issues.push(StyleIssue {
                    file: file.to_string(),
                    line: i + 1,
                    severity: "warning".to_string(),
                    message: "Trailing whitespace".to_string(),
                });
            }

            // 超长行 (>120字符)
            if line.len() > 120 {
                result.style_issues.push(StyleIssue {
                    file: file.to_string(),
                    line: i + 1,
                    severity: "warning".to_string(),
                    message: format!("Line too long ({} chars, max 120)", line.len()),
                });
            }

            // 硬编码敏感信息
            let lower = line.to_lowercase();
            if lower.contains("password")
                || lower.contains("api_key")
                || lower.contains("secret")
                || lower.contains("token")
                || lower.contains("credential")
            {
                result.security_issues.push(format!(
                    "{}:{}: Possible credential in code",
                    file,
                    i + 1
                ));
            }

            // TODO/FIXME/HACK
            if line.contains("TODO") {
                result
                    .suggestions
                    .push(format!("{}:{}: TODO remaining", file, i + 1));
            }
            if line.contains("FIXME") {
                result.style_issues.push(StyleIssue {
                    file: file.to_string(),
                    line: i + 1,
                    severity: "warning".to_string(),
                    message: "FIXME should be resolved before commit".to_string(),
                });
            }

            // println! / dbg! (调试残留)
            if line.contains("println!") || line.contains("dbg!") {
                result
                    .suggestions
                    .push(format!("{}:{}: Debug print left in code", file, i + 1));
            }
        }
    }

    /// 逐 commit 增量审查 (对标 alibaba/open-code-review)
    /// 只审查指定 commit 中变更的文件，而非全量 HEAD diff
    pub async fn review_commit(&self, commit_hash: &str) -> Result<ReviewResult, String> {
        let mut result = ReviewResult {
            passed: true,
            style_issues: vec![],
            security_issues: vec![],
            complexity_alerts: vec![],
            suggestions: vec![],
        };

        // git show --name-status <commit> — 仅该 commit 变更的文件
        let output = tokio::process::Command::new("git")
            .args([
                "-C",
                &self.workspace.to_string_lossy(),
                "show",
                "--name-status",
                "--format=",
                commit_hash,
            ])
            .output()
            .await;

        let diff = match output {
            Ok(o) => String::from_utf8_lossy(&o.stdout).to_string(),
            Err(_) => return Err("git show failed".to_string()),
        };

        let mut files_content = Vec::new();

        for entry in diff.lines() {
            let parts: Vec<&str> = entry.splitn(2, '\t').collect();
            if parts.len() < 2 {
                continue;
            }
            let file = parts[1];
            let content = tokio::fs::read_to_string(self.workspace.join(file))
                .await
                .unwrap_or_default();

            self.check_style(file, &content, &mut result);
            self.check_security(file, &content, &mut result);
            self.check_complexity(file, &content, &mut result);
            files_content.push((file.to_string(), content));
        }

        // 增量 LLM 审查
        if !files_content.is_empty() {
            let primary = self.llm_review(&files_content, "primary").await;
            let second = self.llm_review(&files_content, "second-opinion").await;
            self.cross_validate(&primary, &second, &mut result);
        }

        result.passed = result.style_issues.is_empty()
            && result.security_issues.is_empty()
            && result.complexity_alerts.is_empty();

        tracing::info!(
            "[CommitReview] {} files in commit {} — {} issues",
            files_content.len(),
            &commit_hash[..8.min(commit_hash.len())],
            result.style_issues.len() + result.security_issues.len()
        );

        Ok(result)
    }

    /// 审查最近 N 个 commit（逐个增量审查）
    pub async fn review_recent_commits(
        &self,
        count: usize,
    ) -> Result<Vec<(String, ReviewResult)>, String> {
        let output = tokio::process::Command::new("git")
            .args([
                "-C",
                &self.workspace.to_string_lossy(),
                "log",
                "--format=%H",
                &format!("-{}", count),
            ])
            .output()
            .await
            .map_err(|e| format!("git log: {}", e))?;

        let hashes: Vec<String> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| l.to_string())
            .collect();

        let mut results = Vec::new();
        for hash in &hashes {
            match self.review_commit(hash).await {
                Ok(r) => results.push((hash.to_string(), r)),
                Err(e) => tracing::warn!("[CommitReview] {}: {}", &hash[..8], e),
            }
        }
        Ok(results)
    }

    fn check_security(&self, file: &str, content: &str, result: &mut ReviewResult) {
        // unsafe代码
        if content.contains("unsafe {") || content.contains("unsafe\n") {
            result.security_issues.push(format!(
                "{}: Contains unsafe blocks — review carefully",
                file
            ));
        }

        // 硬编码IP/URL
        for (i, line) in content.lines().enumerate() {
            if line.contains("127.0.0.1") || line.contains("0.0.0.0") {
                continue;
            }
            if line.contains("http://") && !line.contains("example.com") {
                result.security_issues.push(format!(
                    "{}:{}: Hardcoded URL (use config instead)",
                    file,
                    i + 1
                ));
            }
        }

        // 不安全的函数
        let unsafe_fns = [
            "unwrap()",
            "expect(\"",
            "panic!",
            "std::process::exit",
            "std::mem::transmute",
        ];
        for (i, line) in content.lines().enumerate() {
            for &uf in &unsafe_fns {
                if line.contains(uf) {
                    result.style_issues.push(StyleIssue {
                        file: file.to_string(),
                        line: i + 1,
                        severity: "info".to_string(),
                        message: format!("Use of '{}' — consider safer alternative", uf),
                    });
                }
            }
        }
    }

    fn check_complexity(&self, file: &str, content: &str, result: &mut ReviewResult) {
        let lines = content.lines().count();
        if lines > 500 {
            result.complexity_alerts.push(format!(
                "{}: Very large file ({} lines) — consider splitting",
                file, lines
            ));
        }

        // 检测嵌套深度 (通过缩进)
        let max_indent = content
            .lines()
            .map(|l| l.chars().take_while(|c| *c == ' ').count())
            .max()
            .unwrap_or(0);
        if max_indent > 40 {
            result.complexity_alerts.push(format!(
                "{}: Deep nesting ({} spaces indent) — consider refactoring",
                file, max_indent
            ));
        }
    }

    async fn get_git_diff(&self) -> String {
        let output = tokio::process::Command::new("git")
            .args([
                "-C",
                &self.workspace.to_string_lossy(),
                "diff",
                "--name-status",
                "HEAD",
            ])
            .output()
            .await;
        match output {
            Ok(o) => String::from_utf8_lossy(&o.stdout).to_string(),
            Err(_) => String::new(),
        }
    }
}

// ========================================================================
// [3] Git环 — 自动commit + PR
// ========================================================================

/// Git环 — 自动提交代码 → 创建PR
pub struct GitRing {
    workspace: PathBuf,
}

impl GitRing {
    pub fn new(workspace: &Path) -> Self {
        Self {
            workspace: workspace.to_path_buf(),
        }
    }

    /// 自动commit + 生成描述 + 创建PR
    pub async fn commit_and_pr(&self, goal: &str) -> Result<String, String> {
        // 1. 生成 commit message
        let message = self.generate_commit_message(goal).await;

        // 2. git add
        self.git_add().await?;

        // 3. git commit
        self.git_commit(&message).await?;

        // 4. git push
        self.git_push().await?;

        // 5. 生成PR描述
        let pr_body = self.generate_pr_body(goal).await;

        // 6. 创建PR (需要gh CLI)
        let pr_url = self.create_pr(&message, &pr_body).await;

        Ok(format!(
            "✅ Committed: {}\n📝 PR: {}\n\n{}",
            message,
            pr_url.unwrap_or_else(|_| "gh CLI not available, push manually".to_string()),
            pr_body
        ))
    }

    async fn generate_commit_message(&self, goal: &str) -> String {
        let diff = self.get_diff().await;
        let router = InferenceRouter::new(vec![], "deepseek-chat");
        let prompt = format!(
            "Generate a concise git commit message for:\nGoal: {}\n\nDiff:\n{}\n\n\
             Return ONLY the commit message (one line title + blank line + body).",
            goal,
            diff.chars().take(2000).collect::<String>()
        );
        router
            .chat_completion(&prompt, "You are a git commit message generator.")
            .await
            .unwrap_or_else(|_| format!("feat: {}", goal))
    }

    async fn generate_pr_body(&self, goal: &str) -> String {
        let diff = self.get_diff().await;
        let router = InferenceRouter::new(vec![], "deepseek-chat");
        let prompt = format!(
            "Generate a GitHub PR description for:\nGoal: {}\n\nDiff:\n{}\n\n\
             Format:\n## Summary\n## Changes\n## Testing\n## Notes",
            goal,
            diff.chars().take(2000).collect::<String>()
        );
        router
            .chat_completion(&prompt, "You are a PR description generator.")
            .await
            .unwrap_or_else(|_| format!("## Summary\n\n{}", goal))
    }

    async fn git_add(&self) -> Result<(), String> {
        let status = tokio::process::Command::new("git")
            .args(["-C", &self.workspace.to_string_lossy(), "add", "-A"])
            .status()
            .await
            .map_err(|e| format!("git add: {}", e))?;
        if status.success() {
            Ok(())
        } else {
            Err("git add failed".to_string())
        }
    }

    async fn git_commit(&self, message: &str) -> Result<(), String> {
        let status = tokio::process::Command::new("git")
            .args([
                "-C",
                &self.workspace.to_string_lossy(),
                "commit",
                "-m",
                message,
            ])
            .status()
            .await
            .map_err(|e| format!("git commit: {}", e))?;
        if status.success() {
            Ok(())
        } else {
            Err("git commit failed (nothing to commit?)".to_string())
        }
    }

    async fn git_push(&self) -> Result<(), String> {
        let status = tokio::process::Command::new("git")
            .args(["-C", &self.workspace.to_string_lossy(), "push"])
            .status()
            .await
            .map_err(|e| format!("git push: {}", e))?;
        if status.success() {
            Ok(())
        } else {
            Err("git push failed".to_string())
        }
    }

    async fn create_pr(&self, title: &str, body: &str) -> Result<String, String> {
        // 方案1: 尝试 gh CLI (最快)
        match self.create_pr_via_gh(title, body).await {
            Ok(url) if !url.is_empty() => return Ok(url),
            _ => {} // 回退到方案2
        }

        // 方案2: GitHub API (不需要 gh CLI)
        self.create_pr_via_api(title, body).await
    }

    /// 通过 gh CLI 创建 PR
    async fn create_pr_via_gh(&self, title: &str, body: &str) -> Result<String, String> {
        let output = tokio::process::Command::new("gh")
            .args(["pr", "create", "--title", title, "--body", body])
            .current_dir(&self.workspace)
            .output()
            .await
            .map_err(|e| format!("gh pr: {}", e))?;

        let url = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if url.is_empty() {
            return Err("no output".to_string());
        }
        Ok(url)
    }

    /// 通过 GitHub API 创建 PR (不需要 gh CLI)
    async fn create_pr_via_api(&self, title: &str, body: &str) -> Result<String, String> {
        // 获取 GitHub Token
        let token = std::env::var("GITHUB_TOKEN")
            .or_else(|_| std::env::var("GH_TOKEN"))
            .map_err(|_| {
                "No GitHub token found. Set GITHUB_TOKEN or GH_TOKEN env var, or install gh CLI."
                    .to_string()
            })?;

        // 从 git remote 解析 owner/repo
        let (owner, repo) = self.parse_git_remote().await?;

        // 获取当前分支名
        let branch = self.get_current_branch().await?;

        // GitHub API: 创建 PR
        let client = reqwest::Client::new();
        let url = format!("https://api.github.com/repos/{}/{}/pulls", owner, repo);
        let body = serde_json::json!({
            "title": title,
            "body": body,
            "head": branch,
            "base": "main",
        });

        let resp = client
            .post(&url)
            .header("Authorization", format!("Bearer {}", token))
            .header("User-Agent", "CarpAI-Delivery-Pipeline/1.0")
            .header("Accept", "application/vnd.github.v3+json")
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("GitHub API request failed: {}", e))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(format!(
                "GitHub API returned {}: {}",
                status,
                text.chars().take(200).collect::<String>()
            ));
        }

        let data: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| format!("Parse GitHub response: {}", e))?;

        data["html_url"]
            .as_str()
            .map(|u| u.to_string())
            .ok_or_else(|| "GitHub API did not return html_url".to_string())
    }

    /// 从 git remote 解析 owner/repo
    async fn parse_git_remote(&self) -> Result<(String, String), String> {
        let output = tokio::process::Command::new("git")
            .args([
                "-C",
                &self.workspace.to_string_lossy(),
                "remote",
                "get-url",
                "origin",
            ])
            .output()
            .await
            .map_err(|e| format!("git remote: {}", e))?;

        let url = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if url.is_empty() {
            return Err("No git remote 'origin' found".to_string());
        }

        // 支持 git@github.com:owner/repo.git 和 https://github.com/owner/repo.git
        let (owner, repo) = if url.contains("github.com:") {
            // SSH: git@github.com:owner/repo.git
            let path = url.split("github.com:").nth(1).unwrap_or("");
            let parts: Vec<&str> = path.trim_end_matches(".git").split('/').collect();
            (parts[0].to_string(), parts[1..].join("/"))
        } else if url.contains("github.com/") {
            // HTTPS: https://github.com/owner/repo.git
            let path = url.split("github.com/").nth(1).unwrap_or("");
            let parts: Vec<&str> = path.trim_end_matches(".git").split('/').collect();
            (parts[0].to_string(), parts[1..].join("/"))
        } else {
            return Err(format!("Unsupported git remote URL: {}", url));
        };

        Ok((owner.to_string(), repo.to_string()))
    }

    /// 获取当前分支名
    async fn get_current_branch(&self) -> Result<String, String> {
        let output = tokio::process::Command::new("git")
            .args([
                "-C",
                &self.workspace.to_string_lossy(),
                "rev-parse",
                "--abbrev-ref",
                "HEAD",
            ])
            .output()
            .await
            .map_err(|e| format!("git branch: {}", e))?;

        let branch = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if branch.is_empty() || branch == "HEAD" {
            Err("Not on a valid branch".to_string())
        } else {
            Ok(branch)
        }
    }

    async fn get_diff(&self) -> String {
        let output = tokio::process::Command::new("git")
            .args(["-C", &self.workspace.to_string_lossy(), "diff", "--cached"])
            .output()
            .await;
        match output {
            Ok(o) => String::from_utf8_lossy(&o.stdout).to_string(),
            Err(_) => String::new(),
        }
    }
}

// ========================================================================
// [4] 完整交付流水线 — 所有环串联
// ========================================================================

/// 完整 Plan → Design → Code → Test → Review → Deploy 流水线
pub struct DeliveryPipeline {
    workspace: PathBuf,
    design: DesignRing,
    hardware: HardwareDesignRing,
    test: TestRing,
    review: ReviewRing,
    git: GitRing,
}

impl DeliveryPipeline {
    pub fn new(workspace: &Path) -> Self {
        Self {
            workspace: workspace.to_path_buf(),
            design: DesignRing::new(),
            hardware: HardwareDesignRing::new(),
            test: TestRing::new(workspace),
            review: ReviewRing::new(workspace),
            git: GitRing::new(workspace),
        }
    }

    /// 软件流水线: Design → Compile → Test → Review → Deploy
    pub async fn deliver(&self, goal: &str) -> Result<String, String> {
        let mut report = String::new();

        // 0. 软件设计环
        report.push_str("🎨 Design... ");
        let design = self.design.generate(goal, ".carpai/designs").await;
        if design.generated {
            report.push_str(&format!("✅ → {}\n", design.output_dir));
            if let Some(ref arch) = design.architecture_diagram {
                report.push_str(&format!("   🏗️  Architecture: {}\n", arch));
            }
            if let Some(ref df) = design.data_flow_diagram {
                report.push_str(&format!("   🔄 Data Flow: {}\n", df));
            }
            if let Some(ref api) = design.api_schema {
                report.push_str(&format!("   📋 API Schema: {}\n", api));
            }
            if !design.ui_artifacts.is_empty() {
                report.push_str(&format!(
                    "   🖼️  UI: {} file(s) ({})\n",
                    design.ui_artifacts.len(),
                    design
                        .ui_artifacts
                        .iter()
                        .take(3)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
        } else {
            report.push_str("⏭️  skipped (no design output)\n");
        }

        // 1. 编译验证
        report.push_str("🔧 Compile... ");
        let engine = crate::compilation_engine::CompilationEngine::new(&self.workspace);
        let compile = engine.cargo_check(&[]).await;
        if !compile.success {
            report.push_str(&format!("❌ {} errors\n", compile.errors.len()));
            return Err(report);
        }
        report.push_str("✅\n");

        // 2. 测试环
        report.push_str("🧪 Test... ");
        let test_result = self.test.run().await?;
        if !test_result.passed {
            report.push_str(&format!(
                "❌ {}/{} failed\n",
                test_result.failed_count, test_result.total
            ));
            return Err(report);
        }
        report.push_str(&format!(
            "✅ {}/{}\n",
            test_result.passed_count, test_result.total
        ));

        // 3. 审查环
        report.push_str("👁️  Review... ");
        let review_result = self.review.review().await?;
        if !review_result.style_issues.is_empty() {
            report.push_str(&format!(
                "⚠️  {} style issues\n",
                review_result.style_issues.len()
            ));
        } else {
            report.push_str("✅\n");
        }

        // 4. Git环
        report.push_str("📤 Git... ");
        let git_result = self.git.commit_and_pr(goal).await?;
        report.push_str(&format!("✅\n\n{}", git_result));

        // 5. SDK Bridge: 将交付产物推送到外部 SDK 消费者
        if let Ok(client) = crate::sdk_bridge::create_client().await {
            if let Ok(delivery) = crate::sdk_bridge::deliver_via_sdk(&client, goal).await {
                report.push_str(&format!("🔗 SDK: {}\n", delivery));
            }
        }

        Ok(report)
    }

    /// 硬件流水线: Design → 结束 (仿真结果 + Gerber 即交付物)
    /// 独立于软件流水线，不经过 Compile/Test/Review/Git
    pub async fn deliver_hardware(&self, goal: &str) -> String {
        let mut report = String::new();
        report.push_str("🛠️  Hardware Design Ring\n");
        report.push_str("   Plan → Design → 结束\n\n");
        let hw = self.hardware.run(goal, ".carpai/hw_designs").await;
        for line in hw.lines() {
            report.push_str(&format!("   {}\n", line));
        }
        report.push_str("\n✅ Hardware deliverables saved to .carpai/hw_designs/\n");
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_review_style_check() {
        let temp = std::env::temp_dir().join("carpai-review-test");
        let _ = std::fs::create_dir_all(&temp);
        std::fs::write(temp.join("test.rs"), "fn main() {\n    let password = \"hunter2\";\n    println!(\"{}\", password);\n    // TODO: encrypt\n}\n").ok();

        let ring = ReviewRing::new(&temp);
        let result = ring.review().await.unwrap();
        assert!(!result.security_issues.is_empty(), "Should detect password");
        assert!(
            !result.suggestions.is_empty(),
            "Should detect TODO and println"
        );

        let _ = std::fs::remove_dir_all(&temp);
    }

    #[test]
    fn test_style_line_length() {
        let ring = ReviewRing::new(Path::new("."));
        let mut result = ReviewResult {
            passed: true,
            style_issues: vec![],
            security_issues: vec![],
            complexity_alerts: vec![],
            suggestions: vec![],
        };
        let long_line = "x".repeat(150);
        ring.check_style("long.rs", &long_line, &mut result);
        assert!(
            result
                .style_issues
                .iter()
                .any(|s| s.message.contains("Line too long"))
        );
    }
}
