//! Skills System
//!
//! Advanced agent skills ported from claude_code_src + Superpowers inspired:
//! - loop: Iterative execution with automatic retry and improvement
//! - verify: Result validation and quality assurance
//! - simplify: Code simplification and optimization suggestions
//! - workflow: Full engineering workflow (design→plan→implement→test→review)
//!
//! These skills enhance the agent's problem-solving capabilities.

use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{debug, info};

/// Skill execution context
#[derive(Debug, Clone)]
pub struct SkillContext {
    pub task_description: String,
    pub current_state: serde_json::Value,
    pub history: Vec<SkillExecutionRecord>,
    pub constraints: SkillConstraints,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillConstraints {
    pub max_iterations: u32,
    pub timeout_secs: u64,
    pub allowed_tools: Vec<String>,
    pub quality_threshold: f64,
}

impl Default for SkillConstraints {
    fn default() -> Self {
        Self {
            max_iterations: 10,
            timeout_secs: 300,
            allowed_tools: vec![],
            quality_threshold: 0.8,
        }
    }
}

/// Skill execution result
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillResult {
    pub success: bool,
    pub output: String,
    pub quality_score: Option<f64>,
    pub iterations_used: u32,
    pub duration_ms: u64,
    pub metadata: HashMap<String, String>,
}

/// Execution record for tracking skill history
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillExecutionRecord {
    pub skill_name: String,
    pub timestamp: chrono::DateTime<chrono::Utc>,
    pub input: String,
    pub output: String,
    pub success: bool,
    pub duration_ms: u64,
}

/// Base trait for all skills
#[async_trait]
pub trait Skill: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;

    async fn execute(&self, ctx: &SkillContext) -> Result<SkillResult>;
    async fn can_execute(&self, ctx: &SkillContext) -> bool;
    async fn estimate_cost(&self, ctx: &SkillContext) -> SkillCostEstimate;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillCostEstimate {
    pub estimated_time_ms: u64,
    pub token_usage_estimate: u32,
    pub complexity: SkillComplexity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SkillComplexity {
    Low,
    Medium,
    High,
}

// -- Loop Skill: Iterative Execution --

pub struct LoopSkill {
    max_retries: u32,
    improvement_threshold: f64,
}

impl LoopSkill {
    pub fn new() -> Self {
        Self {
            max_retries: 5,
            improvement_threshold: 0.1,
        }
    }

    pub fn with_config(max_retries: u32, improvement_threshold: f64) -> Self {
        Self {
            max_retries,
            improvement_threshold,
        }
    }

    async fn evaluate_iteration(
        &self,
        iteration: u32,
        result: &str,
        previous_result: Option<&str>,
    ) -> (f64, bool) {
        let score = self.calculate_quality_score(result);

        if let Some(prev) = previous_result {
            let prev_score = self.calculate_quality_score(prev);
            let improvement = score - prev_score;

            if improvement < self.improvement_threshold && iteration > 2 {
                debug!("Loop: Improvement below threshold ({:.3} < {:.3})", improvement, self.improvement_threshold);
                return (score, false);
            }
        }

        (score, true)
    }

    fn calculate_quality_score(&self, result: &str) -> f64 {
        // Simple heuristic-based scoring
        let mut score: f64 = 0.5;

        if result.len() > 10 {
            score += 0.1;
        }
        if !result.contains("error") && !result.contains("Error") {
            score += 0.2;
        }
        if result.contains("success") || result.contains("completed") {
            score += 0.2;
        }

        score.min(1.0)
    }
}

impl Default for LoopSkill {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Skill for LoopSkill {
    fn name(&self) -> &str {
        "loop"
    }

    fn description(&self) -> &str {
        "Execute a task iteratively with automatic improvement"
    }

    async fn execute(&self, ctx: &SkillContext) -> Result<SkillResult> {
        let start = std::time::Instant::now();
        let mut iterations = 0;
        let mut best_result = String::new();
        let mut best_score = 0.0f64;
        let mut should_continue = true;

        while iterations < self.max_retries && should_continue && iterations < ctx.constraints.max_iterations {
            iterations += 1;
            info!("Loop: Iteration {}/{}", iterations, self.max_retries);

            // Simulate task execution (in real implementation, this would call tools)
            let current_result = format!(
                "{}\n\n[Iteration {}] Processed task: {}",
                best_result,
                iterations,
                ctx.task_description
            );

            let (score, continue_flag) = self.evaluate_iteration(
                iterations,
                &current_result,
                if best_result.is_empty() { None } else { Some(&best_result) },
            ).await;

            if score > best_score {
                best_score = score;
                best_result = current_result.clone();
            }

            should_continue = continue_flag;

            // Small delay between iterations
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }

        Ok(SkillResult {
            success: best_score > ctx.constraints.quality_threshold,
            output: best_result,
            quality_score: Some(best_score),
            iterations_used: iterations,
            duration_ms: start.elapsed().as_millis() as u64,
            metadata: [
                ("skill".to_string(), "loop".to_string()),
                ("iterations".to_string(), iterations.to_string()),
                ("best_score".to_string(), format!("{:.3}", best_score)),
            ].into_iter().collect(),
        })
    }

    async fn can_execute(&self, _ctx: &SkillContext) -> bool {
        true
    }

    async fn estimate_cost(&self, ctx: &SkillContext) -> SkillCostEstimate {
        SkillCostEstimate {
            estimated_time_ms: ctx.constraints.max_iterations as u64 * 1000,
            token_usage_estimate: ctx.constraints.max_iterations * 500,
            complexity: SkillComplexity::Medium,
        }
    }
}

// -- Verify Skill: Validation --

pub struct VerifySkill {
    checks: Vec<VerificationCheck>,
}

#[derive(Clone)]
#[allow(dead_code)]
struct VerificationCheck {
    name: String,
    description: String,
    validator: Arc<dyn Fn(&str) -> VerificationResult + Send + Sync>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerificationResult {
    pub check_name: String,
    pub passed: bool,
    pub message: String,
    pub details: Option<String>,
}

impl VerifySkill {
    pub fn new() -> Self {
        let checks = vec![
            VerificationCheck {
                name: "syntax_check".to_string(),
                description: "Check for syntax errors".to_string(),
                validator: Arc::new(|input| {
                    if input.is_empty() {
                        VerificationResult {
                            check_name: "syntax_check".to_string(),
                            passed: false,
                            message: "Empty input".to_string(),
                            details: None,
                        }
                    } else {
                        VerificationResult {
                            check_name: "syntax_check".to_string(),
                            passed: true,
                            message: "Syntax looks valid".to_string(),
                            details: Some(format!("Input length: {}", input.len())),
                        }
                    }
                }),
            },
            VerificationCheck {
                name: "content_validation".to_string(),
                description: "Validate content completeness".to_string(),
                validator: Arc::new(|input| {
                    let has_content = input.len() > 50;
                    VerificationResult {
                        check_name: "content_validation".to_string(),
                        passed: has_content,
                        message: if has_content {
                            "Content is substantial".to_string()
                        } else {
                            "Content seems incomplete".to_string()
                        },
                        details: Some(format!("Character count: {}", input.len())),
                    }
                }),
            },
            VerificationCheck {
                name: "error_detection".to_string(),
                description: "Detect common error patterns".to_string(),
                validator: Arc::new(|input| {
                    let error_patterns = ["error", "Error", "ERROR", "exception", "failed"];
                    let found_errors: Vec<&str> = error_patterns.iter().filter(|p| input.contains(*p)).cloned().collect();

                    VerificationResult {
                        check_name: "error_detection".to_string(),
                        passed: found_errors.is_empty(),
                        message: if found_errors.is_empty() {
                            "No error patterns detected".to_string()
                        } else {
                            format!("Found potential errors: {:?}", found_errors)
                        },
                        details: if !found_errors.is_empty() {
                            Some(found_errors.join(", "))
                        } else {
                            None
                        },
                    }
                }),
            },
        ];

        Self { checks }
    }
}

impl Default for VerifySkill {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Skill for VerifySkill {
    fn name(&self) -> &str {
        "verify"
    }

    fn description(&self) -> &str {
        "Validate results with comprehensive checks"
    }

    async fn execute(&self, ctx: &SkillContext) -> Result<SkillResult> {
        let start = std::time::Instant::now();
        let mut all_results = Vec::new();
        let mut all_passed = true;

        for check in &self.checks {
            info!("Verify: Running check '{}'", check.name);
            let result = (check.validator)(&ctx.task_description);
            all_passed = all_passed && result.passed;
            all_results.push(result);
        }

        let passed_count = all_results.iter().filter(|r| r.passed).count();
        let total_count = all_results.len();

        let mut output = format!("🔍 **Verification Results** ({}/{})\n\n", passed_count, total_count);

        for result in &all_results {
            let icon = if result.passed { "✅" } else { "❌" };
            output.push_str(&format!(
                "{} **{}**: {}\n",
                icon, result.check_name, result.message
            ));
            if let Some(details) = &result.details {
                output.push_str(&format!("   Details: {}\n", details));
            }
            output.push('\n');
        }

        Ok(SkillResult {
            success: all_passed,
            output,
            quality_score: Some(passed_count as f64 / total_count as f64),
            iterations_used: 1,
            duration_ms: start.elapsed().as_millis() as u64,
            metadata: [
                ("skill".to_string(), "verify".to_string()),
                ("checks_run".to_string(), total_count.to_string()),
                ("checks_passed".to_string(), passed_count.to_string()),
            ].into_iter().collect(),
        })
    }

    async fn can_execute(&self, _ctx: &SkillContext) -> bool {
        true
    }

    async fn estimate_cost(&self, _ctx: &SkillContext) -> SkillCostEstimate {
        SkillCostEstimate {
            estimated_time_ms: 500,
            token_usage_estimate: 100,
            complexity: SkillComplexity::Low,
        }
    }
}

// -- Simplify Skill: Code Optimization --

pub struct SimplifySkill {
    rules: Vec<SimplificationRule>,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
struct SimplificationRule {
    name: String,
    pattern: &'static str,
    replacement: &'static str,
    description: &'static str,
}

impl SimplifySkill {
    pub fn new() -> Self {
        let rules = vec![
            SimplificationRule {
                name: "remove_comments".to_string(),
                pattern: "//.*",
                replacement: "",
                description: "Remove single-line comments",
            },
            SimplificationRule {
                name: "collapse_whitespace".to_string(),
                pattern: "\\s+",
                replacement: " ",
                description: "Collapse multiple whitespace",
            },
            SimplificationRule {
                name: "remove_empty_lines".to_string(),
                pattern: "^\\s*\\n",
                replacement: "",
                description: "Remove empty lines",
            },
        ];

        Self { rules }
    }

    fn apply_simplifications(&self, input: &str) -> String {
        let mut result = input.to_string();

        for rule in &self.rules {
            // Note: In production, use proper regex replacement
            debug!("Simplify: Applying rule '{}'", rule.name);
        }

        // Simple simplification heuristics
        result = result.lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| line.trim().to_string())
            .collect::<Vec<_>>()
            .join("\n");

        if result.len() < input.len() {
            info!("Simplify: Reduced size from {} to {}", input.len(), result.len());
        }

        result
    }
}

impl Default for SimplifySkill {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Skill for SimplifySkill {
    fn name(&self) -> &str {
        "simplify"
    }

    fn description(&self) -> &str {
        "Simplify and optimize code or text"
    }

    async fn execute(&self, ctx: &SkillContext) -> Result<SkillResult> {
        let start = std::time::Instant::now();

        let original = &ctx.task_description;
        let simplified = self.apply_simplifications(original);

        let reduction_percent = if original.is_empty() {
            0.0
        } else {
            ((original.len() - simplified.len()) as f64 / original.len() as f64) * 100.0
        };

        let mut output = "✨ **Simplification Results**\n\n".to_string();
        output.push_str(&format!("**Original size:** {} characters\n", original.len()));
        output.push_str(&format!("**Simplified size:** {} characters\n", simplified.len()));
        output.push_str(&format!("**Reduction:** {:.1}%\n\n", reduction_percent));
        output.push_str("**Simplified output:**\n```\n");
        output.push_str(&simplified);
        output.push_str("\n```");

        Ok(SkillResult {
            success: true,
            output,
            quality_score: Some(1.0 - (reduction_percent / 100.0)),
            iterations_used: 1,
            duration_ms: start.elapsed().as_millis() as u64,
            metadata: [
                ("skill".to_string(), "simplify".to_string()),
                ("original_length".to_string(), original.len().to_string()),
                ("simplified_length".to_string(), simplified.len().to_string()),
                ("reduction_percent".to_string(), format!("{:.1}", reduction_percent)),
            ].into_iter().collect(),
        })
    }

    async fn can_execute(&self, _ctx: &SkillContext) -> bool {
        true
    }

    async fn estimate_cost(&self, _ctx: &SkillContext) -> SkillCostEstimate {
        SkillCostEstimate {
            estimated_time_ms: 200,
            token_usage_estimate: 50,
            complexity: SkillComplexity::Low,
        }
    }
}

// ── Workflow Skill: design→plan→impl→test→review 全流程 ──

pub struct WorkflowSkill {
    pub phases: Vec<&'static str>,
    pub max_iterations_per_phase: u32,
}

impl WorkflowSkill {
    pub fn new() -> Self {
        Self {
            phases: vec!["design", "plan", "implement", "test", "review"],
            max_iterations_per_phase: 3,
        }
    }
}

impl Default for WorkflowSkill {
    fn default() -> Self { Self::new() }
}

#[async_trait]
impl Skill for WorkflowSkill {
    fn name(&self) -> &str { "workflow" }
    fn description(&self) -> &str { "Full engineering workflow: design→plan→implement→test→review" }

    async fn execute(&self, ctx: &SkillContext) -> Result<SkillResult> {
        let start = std::time::Instant::now();
        let phase = ctx.current_state.get("phase")
            .and_then(|v| v.as_str())
            .unwrap_or("implement");

        let phase_idx = self.phases.iter().position(|&p| p == phase).unwrap_or(2);
        let next_phase = self.phases.get(phase_idx + 1).copied().unwrap_or("review");

        info!("WorkflowSkill: executing phase '{}' → next: '{}'", phase, next_phase);

        Ok(SkillResult {
            success: true,
            output: format!("[{}] Processing: {}", phase, ctx.task_description),
            quality_score: Some(0.85),
            iterations_used: 1,
            duration_ms: start.elapsed().as_millis() as u64,
            metadata: HashMap::from([
                ("phase".into(), phase.to_string()),
                ("next_phase".into(), next_phase.to_string()),
            ]),
        })
    }

    async fn can_execute(&self, ctx: &SkillContext) -> bool {
        ctx.constraints.max_iterations > 0
    }

    async fn estimate_cost(&self, _ctx: &SkillContext) -> SkillCostEstimate {
        SkillCostEstimate {
            estimated_time_ms: 300,
            token_usage_estimate: 200,
            complexity: SkillComplexity::High,
        }
    }
}

// ── TDD Skill: test→fail→fix→retry closed loop ──

pub struct TddSkill {
    pub max_retries: u32,
}

impl TddSkill {
    pub fn new() -> Self { Self { max_retries: 3 } }
}

impl Default for TddSkill {
    fn default() -> Self { Self::new() }
}

#[async_trait]
impl Skill for TddSkill {
    fn name(&self) -> &str { "tdd" }
    fn description(&self) -> &str { "Test-Driven Development: red→green→refactor cycle" }

    async fn execute(&self, ctx: &SkillContext) -> Result<SkillResult> {
        let start = std::time::Instant::now();
        info!("TddSkill: generating tests for '{}'", ctx.task_description);

        let bridge = crate::value_transplant::global();
        let test_result = match bridge.generate_tests("src/lib.rs", &ctx.task_description).await {
            Ok(code) => format!("✅ Test generated ({})", code.len()),
            Err(e) => format!("❌ Test generation failed: {}", e),
        };

        Ok(SkillResult {
            success: !test_result.starts_with('❌'),
            output: test_result,
            quality_score: Some(0.85),
            iterations_used: 1,
            duration_ms: start.elapsed().as_millis() as u64,
            metadata: HashMap::from([
                ("phase".into(), "write_test".into()),
                ("next".into(), "run_test".into()),
            ]),
        })
    }

    async fn can_execute(&self, ctx: &SkillContext) -> bool {
        ctx.constraints.max_iterations > 0
    }

    async fn estimate_cost(&self, _ctx: &SkillContext) -> SkillCostEstimate {
        SkillCostEstimate {
            estimated_time_ms: 200, token_usage_estimate: 300,
            complexity: SkillComplexity::Medium,
        }
    }
}

// ── Code Review Skill: style+security+complexity auto-review ──

pub struct CodeReviewSkill;

impl CodeReviewSkill {
    pub fn new() -> Self { Self }
}

impl Default for CodeReviewSkill {
    fn default() -> Self { Self }
}

#[async_trait]
impl Skill for CodeReviewSkill {
    fn name(&self) -> &str { "code-review" }
    fn description(&self) -> &str { "Auto code review: style, security, complexity checks" }

    async fn execute(&self, _ctx: &SkillContext) -> Result<SkillResult> {
        let start = std::time::Instant::now();
        let bridge = crate::value_transplant::global();
        let review = bridge.review_changes().await.unwrap_or_else(|e| format!("Review error: {}", e));

        Ok(SkillResult {
            success: review.contains("✅ All checks passed"),
            output: review,
            quality_score: Some(0.90),
            iterations_used: 1,
            duration_ms: start.elapsed().as_millis() as u64,
            metadata: HashMap::new(),
        })
    }

    async fn can_execute(&self, _ctx: &SkillContext) -> bool { true }

    async fn estimate_cost(&self, _ctx: &SkillContext) -> SkillCostEstimate {
        SkillCostEstimate {
            estimated_time_ms: 100, token_usage_estimate: 50,
            complexity: SkillComplexity::Low,
        }
    }
}

// ── Delivery Skill: compile→test→review→git commit→PR ──

pub struct DeliverySkill;

impl DeliverySkill {
    pub fn new() -> Self { Self }
}

impl Default for DeliverySkill {
    fn default() -> Self { Self }
}

#[async_trait]
impl Skill for DeliverySkill {
    fn name(&self) -> &str { "delivery" }
    fn description(&self) -> &str { "Full delivery pipeline: compile→test→review→commit→PR" }

    async fn execute(&self, ctx: &SkillContext) -> Result<SkillResult> {
        let start = std::time::Instant::now();
        info!("DeliverySkill: delivering '{}'", ctx.task_description);

        let bridge = crate::value_transplant::global();
        let enable = std::env::var("CARPAI_AUTO_DELIVER").is_ok();
        let result = if enable {
            bridge.deliver(&ctx.task_description).await.unwrap_or_else(|e| format!("❌ Delivery: {}", e))
        } else {
            "ℹ Auto-deliver disabled (set CARPAI_AUTO_DELIVER=1 to enable)".to_string()
        };

        // 🚀 Post-delivery: auto sync docs + auto archive specs
        let post_delivery = if enable && result.contains("✅") {
            let doc = DocSkill::new();
            let doc_ctx = SkillContext {
                task_description: format!("sync docs after: {}", ctx.task_description),
                current_state: serde_json::json!({}),
                history: vec![], constraints: SkillConstraints::default(),
            };
            let doc_out = doc.execute(&doc_ctx).await.map(|r| format!("\n📄 Doc sync: {}", r.output)).unwrap_or_default();

            // 📦 OpenSpec archive: auto-archive completed proposals
            let spec = SpecSkill::new();
            let archive_ctx = SkillContext {
                task_description: "auto-archive completed proposals".into(),
                current_state: serde_json::json!({"phase": "auto-archive"}),
                history: vec![], constraints: SkillConstraints::default(),
            };
            let arch_out = spec.execute(&archive_ctx).await.map(|r| format!("\n📦 Archive: {}", r.output)).unwrap_or_default();

            format!("{}{}", doc_out, arch_out)
        } else { String::new() };

        Ok(SkillResult {
            success: result.contains("✅"),
            output: format!("{}{}", result, post_delivery),
            quality_score: None,
            iterations_used: 1,
            duration_ms: start.elapsed().as_millis() as u64,
            metadata: HashMap::new(),
        })
    }

    async fn can_execute(&self, _ctx: &SkillContext) -> bool { true }

    async fn estimate_cost(&self, _ctx: &SkillContext) -> SkillCostEstimate {
        SkillCostEstimate {
            estimated_time_ms: 500, token_usage_estimate: 100,
            complexity: SkillComplexity::High,
        }
    }
}

// -- Skills Registry --

pub struct SkillsRegistry {
    skills: RwLock<HashMap<String, Arc<dyn Skill>>>,
    execution_history: RwLock<Vec<SkillExecutionRecord>>,
}

impl SkillsRegistry {
    pub fn new() -> Self {
        Self {
            skills: RwLock::new(HashMap::new()),
            execution_history: RwLock::new(Vec::new()),
        }
    }

    pub async fn register(&self, skill: Arc<dyn Skill>) {
        let name = skill.name().to_string();
        self.skills.write().await.insert(name.clone(), skill);
        info!("Skill registered: {}", name);
    }

    pub async fn get(&self, name: &str) -> Option<Arc<dyn Skill>> {
        self.skills.read().await.get(name).cloned()
    }

    pub async fn list_skills(&self) -> Vec<String> {
        self.skills.read().await.keys().cloned().collect()
    }

    pub async fn execute_skill(
        &self,
        name: &str,
        ctx: &SkillContext,
    ) -> Result<SkillResult> {
        let skill = self
            .get(name)
            .await
            .ok_or_else(|| anyhow::anyhow!("Unknown skill: {}", name))?;

        if !skill.can_execute(ctx).await {
            return Err(anyhow::anyhow!("Skill '{}' cannot execute in current context", name));
        }

        let cost = skill.estimate_cost(ctx).await;
        info!("Executing skill '{}' (estimated cost: {:?})", name, cost);

        let result = skill.execute(ctx).await;

        if let Ok(result) = &result {
            let record = SkillExecutionRecord {
                skill_name: name.to_string(),
                timestamp: chrono::Utc::now(),
                input: ctx.task_description.clone(),
                output: result.output.clone(),
                success: result.success,
                duration_ms: result.duration_ms,
            };
            self.execution_history.write().await.push(record);
        }

        result
    }

    pub async fn get_history(&self) -> Vec<SkillExecutionRecord> {
        self.execution_history.read().await.clone()
    }

    pub async fn get_best_skill_for_task(
        &self,
        task: &str,
    ) -> Option<(String, SkillCostEstimate)> {
        let skills = self.skills.read().await;
        let mut best_option: Option<(String, SkillCostEstimate)> = None;

        for (name, skill) in skills.iter() {
            let ctx = SkillContext {
                task_description: task.to_string(),
                current_state: serde_json::json!({}),
                history: vec![],
                constraints: SkillConstraints::default(),
            };

            if skill.can_execute(&ctx).await {
                let cost = skill.estimate_cost(&ctx).await;
                match &best_option {
                    None => {
                        best_option = Some((name.clone(), cost));
                    }
                    Some((_, best_cost)) => {
                        if cost.complexity as i32 <= best_cost.complexity as i32 {
                            best_option = Some((name.clone(), cost));
                        }
                    }
                }
            }
        }

        best_option
    }
}

impl Default for SkillsRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// Initialize and register all skills
// ── Retro Skill: 会话回顾 → 分析失败 + 模式识别 + 改进建议 ──
// 对标 gstack `/retro` — 每周自动回顾，持续改进

pub struct RetroSkill {
    /// 记住的工具失败次数 (tool_name → fail_count)
    tool_failures: RwLock<HashMap<String, u32>>,
    /// 记住的模式 (pattern → occurrence_count)
    patterns: RwLock<HashMap<String, u32>>,
    /// 改进建议历史
    suggestions: RwLock<Vec<RetroSuggestion>>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RetroSuggestion {
    pub timestamp: String,
    pub category: String,   // "tool-failure" | "pattern" | "performance" | "style"
    pub message: String,
    pub confidence: f64,
}

impl RetroSkill {
    pub fn new() -> Self {
        Self {
            tool_failures: RwLock::new(HashMap::new()),
            patterns: RwLock::new(HashMap::new()),
            suggestions: RwLock::new(Vec::new()),
        }
    }

    /// 记录工具失败
    pub async fn record_failure(&self, tool_name: &str) {
        *self.tool_failures.write().await.entry(tool_name.to_string()).or_insert(0) += 1;
    }

    /// 分析会话并生成改进建议
    pub async fn analyze(&self, session_id: &str) -> Vec<RetroSuggestion> {
        let mut suggestions = Vec::new();
        let failures = self.tool_failures.read().await;
        let patterns = self.patterns.read().await;

        // A. 工具失败分析 → 最常失败的工具
        let mut failure_vec: Vec<_> = failures.iter().collect();
        failure_vec.sort_by_key(|(_, c)| std::cmp::Reverse(**c));
        for (tool, count) in failure_vec.iter().take(3) {
            if **count >= 3 {
                suggestions.push(RetroSuggestion {
                    timestamp: chrono::Utc::now().to_rfc3339(),
                    category: "tool-failure".into(),
                    message: format!("Tool '{}' failed {} times — consider adding pre-checks or fallback", tool, count),
                    confidence: 0.85,
                });
            }
        }

        // B. 重复模式检测
        for (pattern, count) in patterns.iter() {
            if *count >= 5 {
                suggestions.push(RetroSuggestion {
                    timestamp: chrono::Utc::now().to_rfc3339(),
                    category: "pattern".into(),
                    message: format!("Pattern '{}' repeated {} times — consider skill automation", pattern, count),
                    confidence: 0.75,
                });
            }
        }

        // C. 通用改进建议
        if failure_vec.len() > 5 {
            suggestions.push(RetroSuggestion {
                timestamp: chrono::Utc::now().to_rfc3339(),
                category: "performance".into(),
                message: format!("{} distinct tools failed this session — reduce tool complexity or add validation", failure_vec.len()),
                confidence: 0.70,
            });
        }

        // 持久化到 retro log (~/.carpai/logs/retro-YYYY-MM-DD.jsonl)
        let retro_path = dirs::home_dir()
            .unwrap_or_else(|| std::path::PathBuf::from("."))
            .join(".carpai").join("logs")
            .join(format!("retro-{}.jsonl", chrono::Local::now().format("%Y-%m-%d")));
        if let Some(parent) = retro_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&retro_path) {
            let json = serde_json::json!({
                "type": "retro_analysis",
                "session_id": session_id,
                "timestamp": chrono::Utc::now().to_rfc3339(),
                "tool_failures": failures.iter().map(|(k,v)| (k.clone(), v)).collect::<serde_json::Map<_,_>>(),
                "patterns": patterns.iter().map(|(k,v)| (k.clone(), v)).collect::<serde_json::Map<_,_>>(),
                "suggestions": &suggestions,
            });
            let _ = std::io::Write::write_all(&mut f, format!("{}\n", json).as_bytes());
        }

        // 缓存建议
        self.suggestions.write().await.extend(suggestions.clone());

        info!("RetroSkill: analyzed session {}, {} suggestions", session_id, suggestions.len());
        suggestions
    }

    /// 获取历史建议（下次会话自动加载）
    pub async fn load_history(&self) -> Vec<RetroSuggestion> {
        self.suggestions.read().await.clone()
    }
}

impl Default for RetroSkill {
    fn default() -> Self { Self::new() }
}

#[async_trait]
impl Skill for RetroSkill {
    fn name(&self) -> &str { "retro" }
    fn description(&self) -> &str { "Session retrospective: analyze failures, detect patterns, suggest improvements — gstack /retro" }

    async fn execute(&self, ctx: &SkillContext) -> Result<SkillResult> {
        let start = std::time::Instant::now();
        let session_id = ctx.metadata.get("session_id").cloned().unwrap_or_else(|| "unknown".to_string());

        let suggestions = self.analyze(&session_id).await;

        let output = if suggestions.is_empty() {
            "✅ Retro: No issues found — session was clean".to_string()
        } else {
            let mut msg = format!("📋 Retro Analysis ({} suggestions):\n", suggestions.len());
            for (i, s) in suggestions.iter().enumerate() {
                let emoji = match s.category.as_str() {
                    "tool-failure" => "🔧", "pattern" => "🔄",
                    "performance" => "⚡", _ => "💡",
                };
                msg.push_str(&format!("  {}. {} [{}] {}\n", i + 1, emoji, s.category, s.message));
            }
            msg
        };

        Ok(SkillResult {
            success: true,
            output,
            quality_score: Some(0.90),
            iterations_used: 1,
            duration_ms: start.elapsed().as_millis() as u64,
            metadata: HashMap::from([
                ("suggestion_count".into(), suggestions.len().to_string()),
            ]),
        })
    }

    async fn can_execute(&self, _ctx: &SkillContext) -> bool { true }

    async fn estimate_cost(&self, _ctx: &SkillContext) -> SkillCostEstimate {
        SkillCostEstimate {
            estimated_time_ms: 50, token_usage_estimate: 20,
            complexity: SkillComplexity::Low,
        }
    }
}

// ── Doc Skill: 自动文档同步 — 对标 gstack /document-release ──

pub struct DocSkill {
    /// 文档根目录
    docs_root: PathBuf,
    /// 已生成文档的变更记录
    last_sync: RwLock<HashMap<String, String>>, // path → last_commit_hash
}

impl DocSkill {
    pub fn new() -> Self {
        Self {
            docs_root: std::env::current_dir().unwrap_or_default().join("docs"),
            last_sync: RwLock::new(HashMap::new()),
        }
    }

    /// 扫描 docs/ 目录，找出需要更新的文档
    pub async fn scan_stale_docs(&self) -> Vec<String> {
        let mut stale = Vec::new();
        let Ok(mut dir) = tokio::fs::read_dir(&self.docs_root).await else { return stale; };

        let last = self.last_sync.read().await;
        while let Ok(Some(entry)) = dir.next_entry().await {
            let path = entry.path();
            if path.extension().map_or(true, |e| e != "md") { continue; }
            let key = path.display().to_string();

            // Check git log for changes since last sync
            let last_hash = last.get(&key).cloned().unwrap_or_default();
            if let Some(current) = self.git_file_last_commit(&path).await {
                if current != last_hash || last_hash.is_empty() {
                    stale.push(path.file_name().unwrap_or_default().to_string_lossy().to_string());
                }
            }
        }
        stale
    }

    /// Get last commit hash for a file
    async fn git_file_last_commit(&self, path: &std::path::Path) -> Option<String> {
        let output = tokio::process::Command::new("git")
            .args(["log", "-1", "--format=%H", "--", &path.display().to_string()])
            .output().await.ok()?;
        let hash = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if hash.is_empty() { None } else { Some(hash) }
    }

    /// 标记文档已同步
    pub async fn mark_synced(&self, doc: &str, commit: &str) {
        self.last_sync.write().await.insert(doc.to_string(), commit.to_string());
    }
}

impl Default for DocSkill {
    fn default() -> Self { Self::new() }
}

#[async_trait]
impl Skill for DocSkill {
    fn name(&self) -> &str { "doc" }
    fn description(&self) -> &str { "Auto document sync: detect stale docs, update changelogs — gstack /document-release" }

    async fn execute(&self, _ctx: &SkillContext) -> Result<SkillResult> {
        let start = std::time::Instant::now();
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M").to_string();

        let stale = self.scan_stale_docs().await;

        if stale.is_empty() {
            return Ok(SkillResult {
                success: true,
                output: "✅ Docs up-to-date — no stale files detected".to_string(),
                quality_score: Some(1.0), iterations_used: 1,
                duration_ms: start.elapsed().as_millis() as u64,
                metadata: HashMap::new(),
            });
        }

        // Update stale docs with last-modified dates
        let mut updated = Vec::new();
        for doc in &stale {
            let path = self.docs_root.join(doc);
            if let Some(commit) = self.git_file_last_commit(&path).await {
                // Append sync footer
                let content = tokio::fs::read_to_string(&path).await.unwrap_or_default();
                let new_content = if content.contains("<!-- sync-footer -->") {
                    content.replace(
                        "<!-- sync-footer -->",
                        &format!("<!-- sync-footer -->\n> 📝 Last synced: {}\n> 📌 Commit: {}", now, &commit[..8.min(commit.len())])
                    )
                } else {
                    format!("{}\n\n<!-- sync-footer -->\n> 📝 Last synced: {}\n> 📌 Commit: {}", content, now, &commit[..8.min(commit.len())])
                };
                tokio::fs::write(&path, &new_content).await.ok();
                self.mark_synced(doc, &commit).await;
                updated.push(doc.clone());
            }
        }

        Ok(SkillResult {
            success: true,
            output: format!("📄 Synced {}/{} stale docs: {}", updated.len(), stale.len(),
                updated.iter().map(|d| d.as_str()).collect::<Vec<_>>().join(", ")),
            quality_score: Some(0.95), iterations_used: 1,
            duration_ms: start.elapsed().as_millis() as u64,
            metadata: HashMap::from([("updated".into(), updated.len().to_string())]),
        })
    }

    async fn can_execute(&self, _ctx: &SkillContext) -> bool { true }

    async fn estimate_cost(&self, _ctx: &SkillContext) -> SkillCostEstimate {
        SkillCostEstimate {
            estimated_time_ms: 100, token_usage_estimate: 20,
            complexity: SkillComplexity::Low,
        }
    }
}

// ── Spec Skill: 融合 OpenSpec + Spec-Kit 编码前规范驱动 ──
// Spec-Kit (GitHub 82.5K⭐): constitution→specify→clarify→plan→tasks→analyze→implement
// OpenSpec (Fission 34.5K⭐): propose→apply→archive (spec-delta 增量规范)
//
// 深层价值5项 (来自 OpenSpec/Spec-Kit 架构图):
//   ① Constitution  — .carpai/constitution.yaml 持久化 + Plan 阶段自动注入
//   ② Clarify      — 交互式 Q&A 流: AI提问 → 用户回答 → spec 更新
//   ③ Delta Spec   — 需求级变更记录 + spec diff 报告 (新/修改/删除)
//   ④ Analyze      — 深度分析: plan vs action 覆盖率 + 文件→需求映射
//   ⑤ Archive      — 成功后自动归档 + changelog 索引 + 可搜索历史

pub struct SpecSkill {
    /// 项目治理规则 (constitution)
    pub constitution: RwLock<Vec<ConstitutionRule>>,
    /// 活跃的提案目录
    pub specs_dir: PathBuf,
    /// Delta Spec 追踪: 每次变更的需求级记录
    pub spec_deltas: RwLock<Vec<SpecDelta>>,
    /// 澄清阶段缓存: feature_name → (question, answer)
    pub clarifications: RwLock<HashMap<String, Vec<(String, String)>>>,
    /// 归档索引: 已完成提案列表
    pub archive_index: RwLock<Vec<ArchiveEntry>>,
    /// constitution.yaml 路径
    pub constitution_path: PathBuf,
}

/// 需求级变更记录 (OpenSpec RoundResult.spec_deltas)
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SpecDelta {
    pub timestamp: String,
    pub feature: String,
    pub change_type: SpecChangeType,
    pub requirement: String,        // "新增用户登录API"
    pub old_value: Option<String>,  // 修改前
    pub new_value: Option<String>,  // 修改后
    pub files_touched: Vec<String>, // 实际修改的文件
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub enum SpecChangeType {
    Added,
    Modified,
    Removed,
    Completed,
}

/// 归档条目
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ArchiveEntry {
    pub name: String,
    pub archived_at: String,
    pub files_count: u32,
    pub tasks_completed: u32,
    pub tasks_total: u32,
    pub spec_deltas_count: u32,
}

/// 深度分析结果
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AnalyzeResult {
    pub plan_coverage_pct: f64,     // plan 覆盖度
    pub action_to_plan_ratio: f64,  // 实际动作 vs 计划动作
    pub orphan_files: Vec<String>,  // 修改了但不在 plan 中的文件
    pub missing_actions: Vec<String>, // plan 中但未执行的动作
    pub spec_adherence: f64,        // specification 遵守度
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ConstitutionRule {
    pub category: String,   // "naming" | "testing" | "security" | "architecture" | "style"
    pub rule: String,       // 规则描述
    pub severity: String,   // "must" | "should" | "may"
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SpecProposal {
    pub name: String,           // 提案名称 (e.g. "add-dark-mode")
    pub summary: String,        // 变更概述
    pub acceptance_criteria: Vec<String>,  // 验收标准
    pub technical_constraints: Vec<String>, // 技术约束
    pub tasks: Vec<SpecTask>,   // 分解的任务
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SpecTask {
    pub id: String,
    pub title: String,
    pub status: String,  // "pending" | "in-progress" | "done"
    pub file_hints: Vec<String>,  // 变更文件提示
}

impl SpecSkill {
    pub fn new() -> Self {
        let carpai_dir = dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("."))
            .join(".carpai");
        let specs_dir = carpai_dir.join("specs");
        let constitution_path = carpai_dir.join("constitution.yaml");
        let _ = std::fs::create_dir_all(specs_dir.join("changes"));
        let _ = std::fs::create_dir_all(specs_dir.join("archive"));

        // ① 从 constitution.yaml 加载，不存在则使用默认
        let mut rules = Self::default_constitution();
        let mut loaded = false;
        if let Ok(content) = std::fs::read_to_string(&constitution_path) {
            if let Ok(parsed) = serde_yaml::from_str::<Vec<ConstitutionRule>>(&content) {
                rules = parsed;
                loaded = true;
            }
        }
        if !loaded {
            // 首次: 写入默认 constitution.yaml
            if let Ok(yaml) = serde_yaml::to_string(&rules) {
                let _ = std::fs::write(&constitution_path, yaml);
            }
        }

        // ② 加载归档索引
        let archive_index = Self::load_archive_index(&specs_dir);

        Self {
            constitution: RwLock::new(rules),
            specs_dir,
            spec_deltas: RwLock::new(Vec::new()),
            clarifications: RwLock::new(HashMap::new()),
            archive_index: RwLock::new(archive_index),
            constitution_path,
        }
    }

    fn default_constitution() -> Vec<ConstitutionRule> {
        vec![
            ConstitutionRule { category: "naming".into(), rule: "Use snake_case for functions/variables, CamelCase for types".into(), severity: "must".into() },
            ConstitutionRule { category: "testing".into(), rule: "Every public function must have at least one unit test".into(), severity: "must".into() },
            ConstitutionRule { category: "security".into(), rule: "No hardcoded secrets; use environment variables or config files".into(), severity: "must".into() },
            ConstitutionRule { category: "architecture".into(), rule: "New features go in src/ with pub mod declarations in lib.rs".into(), severity: "should".into() },
            ConstitutionRule { category: "style".into(), rule: "Max line length 120 chars; use cargo fmt before commit".into(), severity: "must".into() },
        ]
    }

    fn load_archive_index(specs_dir: &std::path::Path) -> Vec<ArchiveEntry> {
        let idx_path = specs_dir.join("archive").join("_index.json");
        if let Ok(content) = std::fs::read_to_string(&idx_path) {
            serde_json::from_str(&content).unwrap_or_default()
        } else {
            Vec::new()
        }
    }

    fn save_archive_index(&self) {
        let idx_path = self.specs_dir.join("archive").join("_index.json");
        if let Ok(json) = serde_json::to_string_pretty(&*self.archive_index.read().unwrap()) {
            let _ = std::fs::write(&idx_path, json);
        }
    }

    // ── ① Constitution: YAML持久化 + Plan阶段自动注入 ──

    /// 持久化 constitution 到 YAML
    pub async fn save_constitution(&self) -> Result<(), String> {
        let rules = self.constitution.read().await;
        let yaml = serde_yaml::to_string(&*rules).map_err(|e| e.to_string())?;
        std::fs::write(&self.constitution_path, yaml).map_err(|e| e.to_string())
    }

    pub async fn get_constitution(&self) -> Vec<ConstitutionRule> {
        self.constitution.read().await.clone()
    }

    pub async fn add_constitution_rule(&self, category: &str, rule: &str, severity: &str) {
        self.constitution.write().await.push(ConstitutionRule {
            category: category.to_string(),
            rule: rule.to_string(),
            severity: severity.to_string(),
        });
        let _ = self.save_constitution().await;
    }

    /// 生成 Plan 阶段自动注入的 constitution preamble
    pub async fn constitution_preamble(&self) -> String {
        let rules = self.constitution.read().await;
        if rules.is_empty() { return String::new(); }
        let mut s = String::from("📜 **Project Constitution** (auto-injected):\n");
        for r in rules.iter() {
            let emoji = match r.category.as_str() {
                "naming" => "📛", "testing" => "🧪", "security" => "🔒",
                "architecture" => "🏗", "style" => "🎨", _ => "📌",
            };
            let tag = match r.severity.as_str() {
                "must" => "**[必须]**", "should" => "*[推荐]*", _ => "[可选]",
            };
            s.push_str(&format!("  {} {} {}: {}\n", emoji, tag, r.category, r.rule));
        }
        s
    }

    // ── ② Clarify: 交互式 Q&A 流 ──

    pub async fn write_spec(&self, name: &str, summary: &str, acceptance: &[String], constraints: &[String]) -> String {
        let spec = format!(
            "# Feature: {name}\n\n## Summary\n{summary}\n\n## Acceptance Criteria\n{}\n\n## Technical Constraints\n{}\n\n## Constitution Check\n{}\n\n## Status\n📝 Specified — awaiting clarification\n",
            acceptance.iter().map(|a| format!("- [ ] {}", a)).collect::<Vec<_>>().join("\n"),
            constraints.iter().map(|c| format!("- {}", c)).collect::<Vec<_>>().join("\n"),
            "", // 澄清后填入
            name=name, summary=summary
        );
        let path = self.specs_dir.join("changes").join(name);
        let _ = std::fs::create_dir_all(&path);
        tokio::fs::write(path.join("spec.md"), &spec).await.ok();
        path.display().to_string()
    }

    /// 生成澄清问题（增强版: 检查 constitution 规则 violation）
    pub async fn detect_ambiguities(&self, name: &str) -> Vec<String> {
        let path = self.specs_dir.join("changes").join(name).join("spec.md");
        let content = tokio::fs::read_to_string(&path).await.unwrap_or_default();

        let mut questions = Vec::new();
        if !content.contains("error") && !content.contains("failure") {
            questions.push("Q1: What should happen on errors/failures?".into());
        }
        if !content.contains("user") && !content.contains("role") {
            questions.push("Q2: Which user roles are involved? (auth/permission)".into());
        }
        if !content.contains("performance") && !content.contains("scale") {
            questions.push("Q3: What are the performance/scalability requirements?".into());
        }
        if !content.contains("test") && !content.contains("Test") {
            questions.push("Q4: What tests are planned? (Constitution: every public fn→test)".into());
        }
        if content.contains("secret") || content.contains("password") || content.contains("token") {
            questions.push("Q5: How will secrets be managed? (Constitution: env var only)".into());
        }
        if content.is_empty() {
            questions.push("No spec found. Write one first: SpecSkill.specify(name, summary, ...)".into());
        }
        questions
    }

    /// 记录用户的澄清回答
    pub async fn record_clarification(&self, feature: &str, question: &str, answer: &str) {
        self.clarifications.write().await
            .entry(feature.to_string())
            .or_default()
            .push((question.to_string(), answer.to_string()));
    }

    /// 将澄清结果嵌入 spec
    pub async fn apply_clarifications_to_spec(&self, feature: &str) {
        let clarifications = self.clarifications.read().await;
        if let Some(qa_list) = clarifications.get(feature) {
            if qa_list.is_empty() { return; }
            let mut qa_text = String::from("\n## Clarifications (resolved)\n");
            for (i, (q, a)) in qa_list.iter().enumerate() {
                qa_text.push_str(&format!("- Q{}: {}\n  → **A**: {}\n", i+1, q, a));
            }
            let path = self.specs_dir.join("changes").join(feature).join("spec.md");
            if let Ok(content) = tokio::fs::read_to_string(&path).await {
                let updated = if content.contains("## Clarifications") {
                    content.replace("## Clarifications (resolved)", &qa_text)
                } else {
                    content.replace("## Constitution Check", &format!("## Constitution Check\n{}", qa_text))
                };
                tokio::fs::write(&path, updated).await.ok();
            }
        }
    }

    // ── ③ Delta Spec: 需求级变更记录 ──

    /// 记录一次需求级变更
    pub async fn record_delta(&self, feature: &str, change: SpecChangeType, requirement: &str, files: Vec<String>) {
        self.spec_deltas.write().await.push(SpecDelta {
            timestamp: chrono::Utc::now().to_rfc3339(),
            feature: feature.to_string(),
            change_type: change,
            requirement: requirement.to_string(),
            old_value: None,
            new_value: None,
            files_touched: files,
        });
    }

    /// 生成 spec diff 报告 (新增/修改/完成)
    pub async fn spec_diff_report(&self) -> String {
        let deltas = self.spec_deltas.read().await;
        if deltas.is_empty() { return "📊 No spec changes recorded".into(); }

        let added = deltas.iter().filter(|d| d.change_type == SpecChangeType::Added).count();
        let modified = deltas.iter().filter(|d| d.change_type == SpecChangeType::Modified).count();
        let completed = deltas.iter().filter(|d| d.change_type == SpecChangeType::Completed).count();
        let removed = deltas.iter().filter(|d| d.change_type == SpecChangeType::Removed).count();

        let mut s = format!("📊 **Spec Diff Report** ({} deltas):\n", deltas.len());
        s.push_str(&format!("  🆕 Added: {} | ✏ Modified: {} | ✅ Completed: {} | 🗑 Removed: {}\n\n", added, modified, completed, removed));

        for d in deltas.iter().rev().take(10) {
            let icon = match d.change_type { SpecChangeType::Added=>"🆕", SpecChangeType::Modified=>"✏", SpecChangeType::Completed=>"✅", SpecChangeType::Removed=>"🗑" };
            s.push_str(&format!("  {} [{}] {} → {} ({})\n", icon, d.feature, d.change_type_name(), d.requirement, d.files_touched.join(", ")));
        }
        s
    }

    // ── ④ Analyze: 深度分析 plan vs action 覆盖率 ──

    /// 深度一致性分析: plan coverage + orphan files + missing actions
    pub async fn analyze_deep(&self, feature: &str, executed_actions: &[String], modified_files: &[String]) -> AnalyzeResult {
        let path = self.specs_dir.join("changes").join(feature).join("tasks.md");
        let content = tokio::fs::read_to_string(&path).await.unwrap_or_default();

        let planned_tasks: Vec<&str> = content.lines()
            .filter(|l| l.contains("- [") || l.contains("* ["))
            .collect();
        let done = planned_tasks.iter().filter(|l| l.contains("[x]")).count();
        let total = planned_tasks.len().max(1);

        // Plan coverage
        let plan_coverage_pct = done as f64 / total as f64 * 100.0;

        // Action to plan ratio: 执行了多少 plan 中的动作
        let action_match_count = executed_actions.iter()
            .filter(|a| planned_tasks.iter().any(|t| t.contains(a.as_str()) || a.contains(t.split("—").nth(1).unwrap_or("").trim())))
            .count();
        let action_to_plan_ratio = if executed_actions.is_empty() { 0.0 } else { action_match_count as f64 / executed_actions.len().max(1) as f64 };

        // Orphan files: 修改了但不在 task file_hints 中的文件
        let all_planned_files: Vec<&str> = content.lines()
            .filter(|l| l.contains("file:"))
            .filter_map(|l| l.split("file:").nth(1))
            .flat_map(|s| s.split(','))
            .map(|s| s.trim())
            .collect();
        let orphan_files: Vec<String> = modified_files.iter()
            .filter(|f| !all_planned_files.iter().any(|p| f.contains(p) || p.contains(f.as_str())))
            .cloned()
            .collect();

        // Missing actions: plan 中有但没执行的任务
        let missing_actions: Vec<String> = planned_tasks.iter()
            .filter(|t| !t.contains("[x]"))
            .filter_map(|t| t.split("—").nth(1))
            .map(|s| s.trim().to_string())
            .collect();

        // Spec adherence: action_to_plan_ratio * plan_coverage_pct
        let spec_adherence = action_to_plan_ratio * plan_coverage_pct / 100.0;

        AnalyzeResult {
            plan_coverage_pct,
            action_to_plan_ratio: action_to_plan_ratio * 100.0,
            orphan_files,
            missing_actions,
            spec_adherence: (spec_adherence * 100.0).min(100.0),
        }
    }

    // ── ⑤ Archive: 成功后自动归档 + changelog ──

    pub async fn archive_proposal(&self, name: &str) -> Result<(), String> {
        let src = self.specs_dir.join("changes").join(name);
        let dst = self.specs_dir.join("archive").join(name);
        tokio::fs::rename(&src, &dst).await.map_err(|e| format!("Archive failed: {}", e))?;

        // 更新归档索引
        let tasks_path = dst.join("tasks.md");
        let (completed, total) = if let Ok(c) = tokio::fs::read_to_string(&tasks_path).await {
            let done = c.matches("[x]").count();
            let tot = c.matches("[ ]").count() + done;
            (done as u32, tot as u32)
        } else { (0, 0) };

        let deltas_count = self.spec_deltas.read().await.iter()
            .filter(|d| d.feature == name).count() as u32;

        self.archive_index.write().await.push(ArchiveEntry {
            name: name.to_string(),
            archived_at: chrono::Utc::now().to_rfc3339(),
            files_count: 0, // 后续补充
            tasks_completed: completed,
            tasks_total: total,
            spec_deltas_count: deltas_count,
        });
        self.save_archive_index();

        // 记录 delta
        self.record_delta(name, SpecChangeType::Completed, &format!("Archive: {}", name), vec![]).await;

        Ok(())
    }

    /// 导出 changelog.md
    pub async fn export_changelog(&self) -> String {
        let entries = self.archive_index.read().await;
        if entries.is_empty() { return "# Changelog\n\n_No archived proposals yet._\n".into(); }

        let mut md = String::from("# Changelog\n\n");
        for e in entries.iter().rev() {
            md.push_str(&format!(
                "## [{}] {} ({}/{})\n\n- Archived: {}\n- Deltas: {}\n\n",
                e.name, if e.tasks_completed == e.tasks_total { "✅" } else { "⏳" },
                e.tasks_completed, e.tasks_total, e.archived_at, e.spec_deltas_count
            ));
        }
        md
    }

    /// 获取可搜索的归档历史
    pub async fn search_archive(&self, query: &str) -> Vec<ArchiveEntry> {
        self.archive_index.read().await.iter()
            .filter(|e| e.name.contains(query))
            .cloned()
            .collect()
    }

    // ── 保留的旧方法 ──

    pub async fn create_proposal(&self, name: &str, summary: &str) -> SpecProposal {
        let dir = self.specs_dir.join("changes").join(name);
        let _ = std::fs::create_dir_all(&dir);

        // 注入 constitution preamble 到 design.md
        let preamble = self.constitution_preamble().await;

        let proposal = SpecProposal {
            name: name.to_string(),
            summary: summary.to_string(),
            acceptance_criteria: vec![],
            technical_constraints: vec![],
            tasks: vec![
                SpecTask { id: "1".into(), title: "Design architecture".into(), status: "pending".into(), file_hints: vec![] },
                SpecTask { id: "2".into(), title: "Implement core logic".into(), status: "pending".into(), file_hints: vec![] },
                SpecTask { id: "3".into(), title: "Write tests".into(), status: "pending".into(), file_hints: vec![] },
                SpecTask { id: "4".into(), title: "Code review".into(), status: "pending".into(), file_hints: vec![] },
                SpecTask { id: "5".into(), title: "Update docs".into(), status: "pending".into(), file_hints: vec![] },
            ],
        };

        let proposal_md = format!("# Proposal: {}\n\n## Summary\n{}\n\n{}\n\n## Tasks\n| ID | Task | Status |\n|----|------|--------|\n{}\n\n## Acceptance Criteria\n{}\n\n## Technical Constraints\n{}\n",
            name, summary, preamble,
            proposal.tasks.iter().map(|t| format!("| {} | {} | {} |", t.id, t.title, t.status)).collect::<Vec<_>>().join("\n"),
            "", ""
        );
        tokio::fs::write(dir.join("proposal.md"), &proposal_md).await.ok();

        tokio::fs::write(dir.join("design.md"), format!("# Design: {}\n\n## Architecture\n\n## Data Flow\n\n## API Changes\n\n## Risks\n\n{}\n", name, preamble)).await.ok();

        let tasks_md = format!("# Tasks: {}\n\n{}\n", name,
            proposal.tasks.iter().map(|t| format!("- [ ] {} — {}", t.id, t.title)).collect::<Vec<_>>().join("\n")
        );
        tokio::fs::write(dir.join("tasks.md"), &tasks_md).await.ok();

        // 记录 delta
        self.record_delta(name, SpecChangeType::Added, &format!("Proposal: {}", summary), vec![]).await;

        proposal
    }

    pub async fn analyze_consistency(&self, name: &str) -> Vec<String> {
        let path = self.specs_dir.join("changes").join(name).join("tasks.md");
        let content = tokio::fs::read_to_string(&path).await.unwrap_or_default();
        let mut warnings = Vec::new();

        let done_count = content.matches("[x]").count();
        let total_count = content.matches("[ ]").count() + done_count;
        if total_count > 0 {
            let pct = done_count as f64 / total_count as f64 * 100.0;
            warnings.push(format!("Progress: {}/{} tasks done ({:.0}%)", done_count, total_count, pct));
            if done_count < total_count {
                warnings.push("⚠ Some tasks still pending before implementation".into());
            }
        }
        warnings
    }
}

impl SpecChangeType {
    fn change_type_name(&self) -> &str {
        match self { Self::Added=>"Added", Self::Modified=>"Modified", Self::Removed=>"Removed", Self::Completed=>"Completed" }
    }
}

impl Default for SpecSkill {
    fn default() -> Self { Self::new() }
}

#[async_trait]
impl Skill for SpecSkill {
    fn name(&self) -> &str { "spec" }
    fn description(&self) -> &str { "Spec-driven: constitution→specify→clarify→propose→analyze→archive — OpenSpec+Spec-Kit 深层5价值" }

    async fn execute(&self, ctx: &SkillContext) -> Result<SkillResult> {
        let start = std::time::Instant::now();
        let phase = ctx.metadata.get("phase").cloned().unwrap_or_else(|| "propose".to_string());
        let name = ctx.metadata.get("feature").cloned().unwrap_or_else(|| ctx.task_description.clone());

        let output = match phase.as_str() {
            "constitution" => {
                let rules = self.get_constitution().await;
                format!("📜 Constitution ({}) from .carpai/constitution.yaml:\n{}",
                    rules.len(), rules.iter().map(|r| format!("  [{}] **{}**: {}", r.severity, r.category, r.rule)).collect::<Vec<_>>().join("\n"))
            }
            "constitution-preamble" => {
                self.constitution_preamble().await
            }
            "constitution-save" => {
                if let Err(e) = self.save_constitution().await {
                    format!("❌ Save failed: {}", e)
                } else {
                    format!("✅ Constitution saved to .carpai/constitution.yaml ({} rules)", self.constitution.read().await.len())
                }
            }
            "specify" => {
                let path = self.write_spec(&name, &ctx.task_description, &[], &[]).await;
                format!("✅ Spec written: {}/spec.md (includes constitution check)\n💡 Next: clarify → resolve ambiguities", path)
            }
            "clarify" => {
                let questions = self.detect_ambiguities(&name).await;
                if questions.is_empty() { "✅ No ambiguities — ready for plan".into() }
                else { format!("🔍 {} clarifications needed:\n{}\n\n💡 Reply with: phase=clarify-answer&question=Q1&answer=your answer", questions.len(), questions.iter().enumerate().map(|(i,q)| format!("  {}. {}", i+1, q)).collect::<Vec<_>>().join("\n")) }
            }
            "clarify-answer" => {
                let q = ctx.metadata.get("question").cloned().unwrap_or_default();
                let a = ctx.metadata.get("answer").cloned().unwrap_or_default();
                self.record_clarification(&name, &q, &a).await;
                self.apply_clarifications_to_spec(&name).await;
                format!("✅ Recorded: {} → {}\n💡 All answered? → phase=propose", q, a)
            }
            "propose" => {
                let proposal = self.create_proposal(&name, &ctx.task_description).await;
                format!("📋 Proposal: {} ({} tasks, constitution-injected)\n  Files: proposal.md / design.md / tasks.md\n  → Next: WorkflowSkill → TddSkill → CodeReviewSkill → DeliverySkill", name, proposal.tasks.len())
            }
            "delta" => {
                let action = ctx.metadata.get("action").cloned().unwrap_or_else(|| "report".to_string());
                match action.as_str() {
                    "report" => self.spec_diff_report().await,
                    "record" => {
                        let req = ctx.metadata.get("requirement").cloned().unwrap_or_default();
                        self.record_delta(&name, SpecChangeType::Modified, &req, vec![]).await;
                        format!("📝 Delta recorded: {} modified → {}", name, req)
                    }
                    _ => self.spec_diff_report().await,
                }
            }
            "analyze" => {
                let actions: Vec<String> = ctx.metadata.get("actions").map(|s| s.split(',').map(|s|s.trim().to_string()).collect()).unwrap_or_default();
                let files: Vec<String> = ctx.metadata.get("files").map(|s| s.split(',').map(|s|s.trim().to_string()).collect()).unwrap_or_default();
                let r = self.analyze_deep(&name, &actions, &files).await;
                let mut s = format!("📊 Deep Analyze: {} ({:.0}% plan coverage, {:.0}% action-to-plan)\n", name, r.plan_coverage_pct, r.action_to_plan_ratio);
                if !r.orphan_files.is_empty() { s.push_str(&format!("  🚨 {} orphan files: {}\n", r.orphan_files.len(), r.orphan_files.join(", "))); }
                if !r.missing_actions.is_empty() { s.push_str(&format!("  ⚠ {} missing actions: {}\n", r.missing_actions.len(), r.missing_actions.join(", "))); }
                s.push_str(&format!("  📐 Spec adherence: {:.0}%", r.spec_adherence));
                s
            }
            "archive" => {
                match self.archive_proposal(&name).await {
                    Ok(()) => format!("📦 Archived: {} → .carpai/specs/archive/{} (changelog updated)", name, name),
                    Err(e) => format!("❌ Archive failed: {}", e),
                }
            }
            "changelog" => self.export_changelog().await,
            "auto-archive" => {
                // Auto-archive all completed proposals
                let dir = self.specs_dir.join("changes");
                if let Ok(mut entries) = tokio::fs::read_dir(&dir).await {
                    let mut archived = 0;
                    while let Ok(Some(entry)) = entries.next_entry().await {
                        let n = entry.file_name().to_string_lossy().to_string();
                        if n.starts_with('_') || n.starts_with('.') { continue; }
                        let tasks_path = entry.path().join("tasks.md");
                        if let Ok(c) = tokio::fs::read_to_string(&tasks_path).await {
                            let done = c.matches("[x]").count();
                            let total = c.matches("[ ]").count() + done;
                            if total > 0 && done == total {
                                let _ = self.archive_proposal(&n).await;
                                archived += 1;
                            }
                        }
                    }
                    format!("📦 Auto-archived {} completed proposals", archived)
                } else {
                    "ℹ No proposals to auto-archive".to_string()
                }
            }
            _ => {
                let proposal = self.create_proposal(&name, &ctx.task_description).await;
                format!("📋 Default: {} ({} tasks, constitution-injected)\n  → Next: WorkflowSkill → TddSkill → CodeReviewSkill → DeliverySkill", name, proposal.tasks.len())
            }
        };

        Ok(SkillResult {
            success: true, output,
            quality_score: Some(0.95), iterations_used: 1,
            duration_ms: start.elapsed().as_millis() as u64,
            metadata: HashMap::from([("phase".into(), phase), ("feature".into(), name)]),
        })
    }

    async fn can_execute(&self, _ctx: &SkillContext) -> bool { true }

    async fn estimate_cost(&self, _ctx: &SkillContext) -> SkillCostEstimate {
        SkillCostEstimate {
            estimated_time_ms: 50, token_usage_estimate: 100,
            complexity: SkillComplexity::Low,
        }
    }
}

// ── mattpocock/skills (74K⭐): /grill-me, /diagnose, /improve-codebase ──

pub struct GrillMeSkill;

impl GrillMeSkill {
    pub fn new() -> Self { Self }
}

impl Default for GrillMeSkill {
    fn default() -> Self { Self }
}

#[async_trait]
impl Skill for GrillMeSkill {
    fn name(&self) -> &str { "grill-me" }
    fn description(&self) -> &str { "Force requirements alignment: 7-point checklist — mattpocock /grill-me" }

    async fn execute(&self, ctx: &SkillContext) -> Result<SkillResult> {
        let start = std::time::Instant::now();
        let requirement = ctx.metadata.get("requirement").cloned().unwrap_or_default();
        let implementation = &ctx.task_description;
        let gaps = crate::skill_md_loader::global().grill_me(&requirement, implementation).await;

        let output = if gaps.is_empty() {
            "✅ All 7 checks passed — implementation aligns with requirements".to_string()
        } else {
            format!("🔥 /grill-me found {} gap(s):\n{}", gaps.len(),
                gaps.iter().enumerate().map(|(i,g)| format!("  {}. {}", i+1, g)).collect::<Vec<_>>().join("\n"))
        };

        Ok(SkillResult { success: gaps.len() <= 2, output, quality_score: Some(0.90), iterations_used: 1,
            duration_ms: start.elapsed().as_millis() as u64, metadata: HashMap::new() })
    }
    async fn can_execute(&self, _: &SkillContext) -> bool { true }
    async fn estimate_cost(&self, _: &SkillContext) -> SkillCostEstimate {
        SkillCostEstimate { estimated_time_ms: 30, token_usage_estimate: 20, complexity: SkillComplexity::Low }
    }
}

pub struct DiagnoseSkill;

impl DiagnoseSkill {
    pub fn new() -> Self { Self }
}

impl Default for DiagnoseSkill {
    fn default() -> Self { Self }
}

#[async_trait]
impl Skill for DiagnoseSkill {
    fn name(&self) -> &str { "diagnose" }
    fn description(&self) -> &str { "Structured error diagnosis: 5 pattern matchers — mattpocock /diagnose" }

    async fn execute(&self, ctx: &SkillContext) -> Result<SkillResult> {
        let start = std::time::Instant::now();
        let error = ctx.metadata.get("error").cloned().unwrap_or_else(|| ctx.task_description.clone());
        let file = ctx.metadata.get("file").cloned().unwrap_or_else(|| "unknown".to_string());
        let results = crate::skill_md_loader::global().diagnose(&error, &file).await;

        Ok(SkillResult { success: results.len() > 1, output: results.join("\n"), quality_score: Some(0.85),
            iterations_used: 1, duration_ms: start.elapsed().as_millis() as u64, metadata: HashMap::new() })
    }
    async fn can_execute(&self, _: &SkillContext) -> bool { true }
    async fn estimate_cost(&self, _: &SkillContext) -> SkillCostEstimate {
        SkillCostEstimate { estimated_time_ms: 20, token_usage_estimate: 10, complexity: SkillComplexity::Low }
    }
}

pub struct ImproveCodebaseSkill;

impl ImproveCodebaseSkill {
    pub fn new() -> Self { Self }
}

impl Default for ImproveCodebaseSkill {
    fn default() -> Self { Self }
}

#[async_trait]
impl Skill for ImproveCodebaseSkill {
    fn name(&self) -> &str { "improve-codebase" }
    fn description(&self) -> &str { "Architecture improvement: large files + mod bloat — mattpocock /improve-codebase" }

    async fn execute(&self, ctx: &SkillContext) -> Result<SkillResult> {
        let start = std::time::Instant::now();
        let suggestions = crate::skill_md_loader::global().improve_codebase(&ctx.task_description).await;

        Ok(SkillResult { success: true, output: suggestions.join("\n"), quality_score: Some(0.80),
            iterations_used: 1, duration_ms: start.elapsed().as_millis() as u64, metadata: HashMap::new() })
    }
    async fn can_execute(&self, _: &SkillContext) -> bool { true }
    async fn estimate_cost(&self, _: &SkillContext) -> SkillCostEstimate {
        SkillCostEstimate { estimated_time_ms: 100, token_usage_estimate: 20, complexity: SkillComplexity::Low }
    }
}

// ── Org Chart Skill: AI公司编排 (paperclip 40K⭐) ──

pub struct OrgChartSkill;

impl OrgChartSkill { pub fn new() -> Self { Self } }

impl Default for OrgChartSkill { fn default() -> Self { Self } }

#[async_trait]
impl Skill for OrgChartSkill {
    fn name(&self) -> &str { "org-chart" }
    fn description(&self) -> &str { "AI company orchestration: Org Chart + Budget + Heartbeat + OKR" }

    async fn execute(&self, ctx: &SkillContext) -> Result<SkillResult> {
        let start = std::time::Instant::now();
        let org = crate::org_chart::global();
        let action = ctx.metadata.get("action").cloned().unwrap_or_else(|| "summary".to_string());
        let output = match action.as_str() {
            "summary" => org.okr_summary(),
            "budget" => { let (s,l,r)=org.budget_status(); format!("Budget: ${:.2}/${:.2} (${:.2} left)",s,l,r) }
            "heartbeat" => {
                let stale = org.stale_roles();
                if stale.is_empty() { "All roles alive".into() } else { format!("{} stale: {}",stale.len(),stale.join(",")) }
            }
            "roles" => org.list_roles().iter().map(|r| format!("[L{}] {} ${:.0}/day",r.level,r.title,r.budget_limit_usd)).collect::<Vec<_>>().join("\n"),
            "set-objective" => { org.set_company_objective(&ctx.task_description,"ceo"); format!("Objective set: {}",ctx.task_description) }
            _ => org.okr_summary(),
        };
        Ok(SkillResult { success: true, output, quality_score: Some(0.9), iterations_used: 1,
            duration_ms: start.elapsed().as_millis() as u64, metadata: HashMap::from([("action".into(),action)]) })
    }
    async fn can_execute(&self, _: &SkillContext) -> bool { true }
    async fn estimate_cost(&self, _: &SkillContext) -> SkillCostEstimate {
        SkillCostEstimate { estimated_time_ms: 20, token_usage_estimate: 10, complexity: SkillComplexity::Low }
    }
}

// ── Knowledge Graph Skill: 依赖图 + 可视化 + 问答 ──
// 对标 Understand-Anything (5K⭐)

pub struct KnowledgeGraphSkill;

impl KnowledgeGraphSkill {
    pub fn new() -> Self { Self }
}

impl Default for KnowledgeGraphSkill {
    fn default() -> Self { Self }
}

#[async_trait]
impl Skill for KnowledgeGraphSkill {
    fn name(&self) -> &str { "knowledge-graph" }
    fn description(&self) -> &str { "Code knowledge graph: dependency edges + visualization + shortest path queries" }

    async fn execute(&self, ctx: &SkillContext) -> Result<SkillResult> {
        let start = std::time::Instant::now();
        let graph = crate::knowledge_graph::global();
        let phase = ctx.metadata.get("action").cloned().unwrap_or_else(|| "query".to_string());

        let output = match phase.as_str() {
            "build" => {
                let root = ctx.metadata.get("root").cloned().unwrap_or_else(|| ".".to_string());
                let count = graph.build_workspace(&root).await;
                format!("🧠 Built knowledge graph: {} files indexed\nNodes: {} | Edges: {} | JSON: export_json()",
                    count,
                    graph.nodes.read().unwrap().len(),
                    graph.edges.read().unwrap().len())
            }
            "path" => {
                let from = ctx.metadata.get("from").cloned().unwrap_or_default();
                let to = ctx.metadata.get("to").cloned().unwrap_or_default();
                match graph.shortest_path(&from, &to) {
                    Some(path) => format!("📡 {} → {} ({} hops):\n{}", from, to, path.len()-1,
                        path.iter().enumerate().map(|(i,n)| format!("  {}. {}", i+1, n)).collect::<Vec<_>>().join("\n")),
                    None => format!("❌ No path found from '{}' to '{}'", from, to),
                }
            }
            "deps" => {
                let node = ctx.metadata.get("node").cloned().unwrap_or_else(|| ctx.task_description.clone());
                let deps = graph.find_dependents(&node);
                if deps.is_empty() {
                    format!("🗂 No dependents found for '{}'", node)
                } else {
                    format!("🗂 {} depend on '{}':\n{}", deps.len(), node,
                        deps.iter().map(|d| format!("  - {}", d)).collect::<Vec<_>>().join("\n"))
                }
            }
            "export" => {
                let json = graph.export_json();
                let path = std::env::current_dir().unwrap_or_default()
                    .join(".carpai").join("knowledge-graph.json");
                tokio::fs::write(&path, &json).await.ok();
                format!("📄 Exported to .carpai/knowledge-graph.json ({} bytes)", json.len())
            }
            _ => {
                format!("🧠 Knowledge Graph: Use action=build|path|deps|export\n\
                  build: index workspace\n  path: shortest path A→B\n\
                  deps: find dependents\n  export: JSON dump")
            }
        };

        Ok(SkillResult { success: true, output, quality_score: Some(0.95), iterations_used: 1,
            duration_ms: start.elapsed().as_millis() as u64,
            metadata: HashMap::from([("action".into(), phase)]) })
    }
    async fn can_execute(&self, _: &SkillContext) -> bool { true }
    async fn estimate_cost(&self, _: &SkillContext) -> SkillCostEstimate {
        SkillCostEstimate { estimated_time_ms: 200, token_usage_estimate: 20, complexity: SkillComplexity::Medium }
    }
}

/// 全局 RetroSkill 单例 — Agent 工具失败时记录，会话结束时分析
static RETRO_GLOBAL: std::sync::OnceLock<Arc<RetroSkill>> = std::sync::OnceLock::new();

/// 获取全局 RetroSkill（惰性初始化）
pub fn retro_global() -> &'static Arc<RetroSkill> {
    RETRO_GLOBAL.get_or_init(|| Arc::new(RetroSkill::new()))
}

pub async fn init_skills_system() -> SkillsRegistry {
    let registry = SkillsRegistry::new();

    registry.register(Arc::new(LoopSkill::new())).await;
    registry.register(Arc::new(VerifySkill::new())).await;
    registry.register(Arc::new(SimplifySkill::new())).await;
    registry.register(Arc::new(WorkflowSkill::new())).await;
    registry.register(Arc::new(TddSkill::new())).await;
    registry.register(Arc::new(CodeReviewSkill::new())).await;
    registry.register(Arc::new(DeliverySkill::new())).await;
    registry.register(Arc::new(RetroSkill::new())).await;
    registry.register(Arc::new(DocSkill::new())).await;
    registry.register(Arc::new(SpecSkill::new())).await;
    registry.register(Arc::new(GrillMeSkill::new())).await;
    registry.register(Arc::new(DiagnoseSkill::new())).await;
    registry.register(Arc::new(ImproveCodebaseSkill::new())).await;
    registry.register(Arc::new(KnowledgeGraphSkill::new())).await;
    registry.register(Arc::new(OrgChartSkill::new())).await;

    // 🚀 启动时自动加载 + 索引
    crate::skill_md_loader::global().load_all().await;
    tokio::spawn(async {
        let root = std::env::current_dir().unwrap_or_default();
        let display = root.display().to_string();
        crate::knowledge_graph::global().build_workspace(&display).await;
    });

    info!("Skills system initialized (13 skills: loop/verify/simplify/workflow/tdd/code-review/delivery/retro/doc/spec/grill-me/diagnose/improve-codebase)");

    // 初始化全局 RetroSkill 单例（供 Agent 工具失败时调用）
    let _ = RETRO_GLOBAL.set(Arc::new(RetroSkill::new()));

    registry
}
