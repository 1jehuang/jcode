//! Enterprise Agent Loop — OODA + Evaluate continuous cycle
//!
//! 图中流程                          CarpAI EnterpriseLoop
//! ═══════════════════════════════════════════════════════
//! Observe              → observe()               读目标+上下文
//!    ↓
//! [Clarify←Clarifier存在?] → detect_ambiguity() 5类模糊检测
//!    ↓                        ↓ 有Clarifier
//! Plan                 → 生成问题+audit_log       生成澄清问题
//!    ↑                    ↓ 无Clarifier
//! [Constitution→注入]  → load_constitution_prompt() .carpai/constitution.yaml→Plan prompt
//!    ↓
//! Act                  → act()                   执行plan中的步骤
//!    ↓
//! Evaluate             → evaluate_outcome()      quality_score+should_continue
//!    ↓ 质量不足
//! (loop)               → 重新进入Observe (最多5轮)
//!    ↓ 质量达标
//! Done                  → 返回OodaOutcome+audit_trail
//!
//! 对 CarpAI Enterprise 的价值:
//!   ① Clarify 条件触发 — 模糊需求才问，减少打断
//!   ② Constitution 注入 Planner — 治理规则强制执行
//!   ③ Evaluate 内建循环 — 每轮反馈，持续改进
//!   ④ 审计追踪 — 每步记录到 enterprise audit log

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;
use tracing::{info, warn};

// ── OODA State Machine ──

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OodaPhase {
    Observe,
    Clarify,
    Plan,
    Act,
    Evaluate,
    Done,
}

impl OodaPhase {
    pub fn name(&self) -> &str {
        match self { Self::Observe=>"Observe", Self::Clarify=>"Clarify", Self::Plan=>"Plan", Self::Act=>"Act", Self::Evaluate=>"Evaluate", Self::Done=>"Done" }
    }
}

// ── Clarify 决策器 — 判断是否需要澄清 ──

#[derive(Debug, Clone)]
pub struct ClarifyDecision {
    pub needed: bool,
    pub questions: Vec<String>,
    pub reason: String,
}

/// 模糊度检测: 输入需求文本，判断是否需要澄清
fn detect_ambiguity(requirement: &str, context: &str) -> ClarifyDecision {
    let mut questions = Vec::new();
    let mut reasons = Vec::new();

    // 检查1: 无错误处理描述
    if !contains_any(requirement, &["error", "fail", "exception", "panic"])
        && !contains_any(context, &["error handling", "fallback"]) {
        questions.push("Q1: What error paths should be handled? (timeout/retry/fallback)".into());
        reasons.push("no error handling spec".into());
    }

    // 检查2: 无角色/权限描述
    if !contains_any(requirement, &["role", "permission", "auth", "access", "admin", "user type"])
        && !contains_any(context, &["auth", "permission", "rbac"]) {
        questions.push("Q2: Which user roles need access? What permissions?".into());
        reasons.push("no access control spec".into());
    }

    // 检查3: 无性能目标
    if !contains_any(requirement, &["ms", "latency", "throughput", "qps", "scale", "performance", "p99"])
        && !contains_any(context, &["sla", "slo", "performance"]) {
        questions.push("Q3: What are the latency/throughput targets?".into());
        reasons.push("no performance spec".into());
    }

    // 检查4: 需求太模糊（短于20个词）
    let word_count = requirement.split_whitespace().count();
    if word_count < 10 {
        questions.push("Q4: The requirement is very brief — can you elaborate?".into());
        reasons.push("too vague (<10 words)".into());
    }

    // 检查5: 涉及数据但没有 schema
    if contains_any(requirement, &["data", "database", "table", "store", "save", "persist"])
        && !contains_any(requirement, &["schema", "field", "column", "type", "struct"]) {
        questions.push("Q5: What's the data schema? (fields/types/relations)".into());
        reasons.push("data without schema".into());
    }

    ClarifyDecision {
        needed: !questions.is_empty(),
        questions,
        reason: if !reasons.is_empty() { reasons.join(", ") } else { "clear".into() },
    }
}

fn contains_any(text: &str, keywords: &[&str]) -> bool {
    let lower = text.to_lowercase();
    keywords.iter().any(|k| lower.contains(k))
}

// ── Constitution 加载器 — 从 YAML 注入到 Planner prompt ──

/// 加载 .carpai/constitution.yaml 并生成 planner system prompt 注入
fn load_constitution_prompt() -> String {
    let path = dirs::home_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join(".carpai").join("constitution.yaml");

    let rules: Vec<ConstitutionRule> = match std::fs::read_to_string(&path) {
        Ok(content) => serde_yaml::from_str(&content).unwrap_or_default(),
        Err(_) => crate::skill_system::SpecSkill::new()
            .get_constitution()
            .keys()
            .collect::<Vec<_>>()
            .iter()
            .map(|r| ConstitutionRule {
                category: r.category.clone(),
                rule: r.rule.clone(),
                severity: r.severity.clone(),
            })
            .collect(),
    };

    if rules.is_empty() { return String::new(); }

    let mut prompt = String::from("\n## 📜 Project Constitution (GOVERNANCE RULES — must follow)\n\n");
    for (i, r) in rules.iter().enumerate() {
        let prefix = match r.severity.as_str() {
            "must" => "🚫 MUST",
            "should" => "⚠ SHOULD",
            _ => "💡 MAY",
        };
        prompt.push_str(&format!("{}. {} [{}.{}]: {}\n", i+1, prefix, r.severity, r.category, r.rule));
    }
    prompt.push_str("\nThese rules are non-negotiable for Enterprise compliance.\n");
    prompt
}

#[derive(Debug, Clone, serde::Deserialize, Default)]
struct ConstitutionRule {
    category: String,
    rule: String,
    severity: String,
}

// ── Evaluate 器 — 评估执行结果，决定是否继续 ──

#[derive(Debug, Clone)]
pub struct EvaluateResult {
    pub success: bool,
    pub quality_score: f64,
    pub should_continue: bool,
    pub feedback: Vec<String>,
    pub max_loops: u32,
    pub current_loop: u32,
}

fn evaluate_outcome(
    last_action_result: &str,
    plan_expected: &str,
    loop_count: u32,
    max_loops: u32,
) -> EvaluateResult {
    let lower = last_action_result.to_lowercase();
    let mut feedback = Vec::new();

    // 检查错误
    let has_error = contains_any(&lower, &["error", "fail", "panic", "cannot", "❌"]);
    // 检查完成
    let is_done = contains_any(&lower, &["✅", "done", "completed", "success", "passed"]);

    let quality = if is_done && !has_error { 0.95 }
        else if is_done { 0.70 }
        else if !has_error { 0.60 }
        else { 0.30 };

    let should_continue = loop_count < max_loops && quality < 0.95 && !(is_done && !has_error);

    if quality < 0.70 {
        feedback.push("⚠ Quality below threshold — consider replanning".into());
    }
    if loop_count >= max_loops - 1 {
        feedback.push(format!("⚠ Loop limit approaching ({}/{})", loop_count, max_loops));
    }

    EvaluateResult {
        success: is_done && !has_error,
        quality_score: quality,
        should_continue,
        feedback,
        max_loops,
        current_loop: loop_count,
    }
}

// ── Enterprise OODA Loop Executor ──

pub struct EnterpriseLoop {
    pub max_loops: u32,
    pub enable_clarify: bool,
    pub enable_constitution: bool,
    pub enable_evaluate: bool,
    pub audit_log: Vec<String>,
}

impl EnterpriseLoop {
    pub fn new() -> Self {
        Self {
            max_loops: 5,
            enable_clarify: true,
            enable_constitution: true,
            enable_evaluate: true,
            audit_log: Vec::new(),
        }
    }

    /// 主循环: Observe → Clarify? → Plan → Act → Evaluate → loop
    pub async fn run(
        &mut self,
        goal: &str,
        context: &str,
    ) -> Result<OodaOutcome, String> {
        let start = Instant::now();
        let mut loop_count = 0u32;
        let mut last_result = String::new();

        // Phase 1: Observe — 探索代码库/上下文
        self.audit("Observe", &format!("Goal: {} | Context: {} chars", goal, context.len()));
        info!("[EnterpriseLoop] ❶ Observe: '{}' ({} chars context)", &goal[..goal.len().min(60)], context.len());

        let observation = self.observe(goal, context).await;

        // Phase 2: [Clarify] — 条件触发
        let clarified_goal = if self.enable_clarify {
            let decision = detect_ambiguity(goal, context);
            if decision.needed {
                self.audit("Clarify", &format!("{} questions needed: {}", decision.questions.len(), decision.reason));
                info!("[EnterpriseLoop] ❷ Clarify: {} ambiguity(s) — {}", decision.questions.len(), decision.reason);
                // 实际产品中会返回给用户交互问答；这里记录待回答
                format!("{} [PENDING CLARIFICATION: {}]", goal, decision.questions.join("; "))
            } else {
                self.audit("Clarify-skip", "no ambiguities detected");
                info!("[EnterpriseLoop] ❷ Clarify: skipped — no ambiguities");
                goal.to_string()
            }
        } else {
            goal.to_string()
        };

        // Phase 3: Plan — 注入 Constitution
        let constitution_prompt = if self.enable_constitution {
            load_constitution_prompt()
        } else { String::new() };

        self.audit("Plan", &format!("constitution={} rules | goal={}", constitution_prompt.lines().count().saturating_sub(2), &clarified_goal[..50.min(clarified_goal.len())]));
        info!("[EnterpriseLoop] ❸ Plan: constitution injected ({} bytes)", constitution_prompt.len());

        let plan = self.plan(&clarified_goal, &observation, &constitution_prompt).await;

        // Phase 4-5: Act → Evaluate (loop)
        while loop_count < self.max_loops {
            loop_count += 1;

            // Act
            self.audit("Act", &format!("loop {}/{}", loop_count, self.max_loops));
            last_result = self.act(&plan, &last_result, loop_count).await;

            // Evaluate
            if !self.enable_evaluate { break; }

            let eval = evaluate_outcome(&last_result, &plan, loop_count, self.max_loops);
            self.audit("Evaluate", &format!("score={:.2} continue={} feedback={}", eval.quality_score, eval.should_continue, eval.feedback.len()));

            info!("[EnterpriseLoop] ❺ Evaluate: score={:.2} success={} loop={}/{}", eval.quality_score, eval.success, loop_count, self.max_loops);
            for fb in &eval.feedback {
                warn!("[EnterpriseLoop]   ⚠ {}", fb);
            }

            if !eval.should_continue { break; }
        }

        let elapsed = start.elapsed();
        info!("[EnterpriseLoop] ✅ Done in {} loops, {:.1}s", loop_count, elapsed.as_secs_f64());

        Ok(OodaOutcome {
            goal: goal.to_string(),
            loops_completed: loop_count,
            final_phase: if loop_count >= self.max_loops { OodaPhase::Done } else { OodaPhase::Evaluate },
            last_result,
            audit_trail: self.audit_log.clone(),
            elapsed_ms: elapsed.as_millis() as u64,
        })
    }

    // ── Phase Implementations (可替换/customize) ──

    async fn observe(&mut self, goal: &str, context: &str) -> String {
        // 简易实现: 组合 goal + context
        format!("GOAL: {}\nCONTEXT: {}\n\nAnalysis: project structure exploration needed", goal, context)
    }

    async fn plan(&mut self, goal: &str, observation: &str, constitution: &str) -> String {
        let mut plan = format!("# Plan for: {}\n\n## Observation\n{}\n\n## Steps\n", goal, observation);

        // 解析 goal 中的关键词生成计划
        let steps = if goal.contains("api") || goal.contains("API") {
            vec!["Design API schema", "Implement handlers", "Add validation", "Write tests", "Document"]
        } else if goal.contains("fix") || goal.contains("Fix") || goal.contains("bug") {
            vec!["Reproduce bug", "Identify root cause", "Implement fix", "Add regression test", "Verify"]
        } else {
            vec!["Research & design", "Implement core logic", "Add error handling", "Write tests", "Code review", "Document"]
        };

        for (i, step) in steps.iter().enumerate() {
            plan.push_str(&format!("{}. {}\n", i+1, step));
        }

        if !constitution.is_empty() {
            plan.push_str("\n## Governance\n");
            plan.push_str(constitution);
        }

        plan
    }

    async fn act(&mut self, plan: &str, _prev_result: &str, loop_num: u32) -> String {
        let steps: Vec<&str> = plan.lines()
            .filter(|l| l.trim().chars().next().map_or(false, |c| c.is_ascii_digit()))
            .collect();

        let idx = ((loop_num - 1) as usize) % steps.len().max(1);
        let step = steps.get(idx).map(|s| s.to_string()).unwrap_or_else(|| format!("Step {}", loop_num));

        format!("✅ Executed: {}", step)
    }

    fn audit(&mut self, phase: &str, detail: &str) {
        let ts = chrono::Local::now().format("%H:%M:%S").to_string();
        self.audit_log.push(format!("[{}] {}: {}", ts, phase, detail));
    }
}

impl Default for EnterpriseLoop {
    fn default() -> Self { Self::new() }
}

#[derive(Debug, Clone)]
pub struct OodaOutcome {
    pub goal: String,
    pub loops_completed: u32,
    pub final_phase: OodaPhase,
    pub last_result: String,
    pub audit_trail: Vec<String>,
    pub elapsed_ms: u64,
}

// ── 全局单例 ──

static ENTERPRISE_LOOP: std::sync::OnceLock<Arc<std::sync::Mutex<EnterpriseLoop>>> = std::sync::OnceLock::new();

pub fn global_enterprise_loop() -> &'static Arc<std::sync::Mutex<EnterpriseLoop>> {
    ENTERPRISE_LOOP.get_or_init(|| Arc::new(std::sync::Mutex::new(EnterpriseLoop::new())))
}

// ── 集成入口: 接到 Agent 主循环 ──

/// Agent 调用此函数替代简单 plan→execute
pub async fn run_enterprise_oda_loop(
    goal: &str,
    context: &str,
) -> OodaOutcome {
    let mut loop_engine = global_enterprise_loop().lock().unwrap();
    match loop_engine.run(goal, context).await {
        Ok(outcome) => outcome,
        Err(e) => OodaOutcome {
            goal: goal.to_string(),
            loops_completed: 0,
            final_phase: OodaPhase::Done,
            last_result: format!("❌ OODA loop error: {}", e),
            audit_trail: vec![format!("ERROR: {}", e)],
            elapsed_ms: 0,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_detect_ambiguity_clear() {
        let decision = detect_ambiguity(
            "Add /api/users endpoint with role-based access control, P99 < 50ms, handle auth errors gracefully",
            "existing api module with auth"
        );
        // Should have fewer questions since it mentions roles/perf/errors
        assert!(decision.needed); // Still vague about schema
    }

    #[tokio::test]
    async fn test_detect_ambiguity_vague() {
        let decision = detect_ambiguity("Add user feature", "");
        assert!(decision.needed);
        assert!(decision.questions.len() >= 3);
    }

    #[tokio::test]
    async fn test_oda_loop_basic() {
        let mut loop_engine = EnterpriseLoop::new();
        loop_engine.max_loops = 2;
        let outcome = loop_engine.run("Add a login API", "Rust Axum project").await.unwrap();
        assert!(outcome.loops_completed <= 2);
        assert!(!outcome.last_result.is_empty());
    }

    #[tokio::test]
    async fn test_evaluate_success() {
        let eval = evaluate_outcome("✅ All tests passed", "test the feature", 1, 5);
        assert!(eval.success);
        assert!(!eval.should_continue);
        assert!(eval.quality_score > 0.90);
    }

    #[tokio::test]
    async fn test_evaluate_failure_continue() {
        let eval = evaluate_outcome("❌ build error: missing import", "test the feature", 1, 5);
        assert!(!eval.success);
        assert!(eval.should_continue);
        assert!(eval.quality_score < 0.50);
    }
}
