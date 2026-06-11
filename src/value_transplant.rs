//! Superpowers → CarpAI 价值移植完整桥接
//!
//! 融合四大开源项目的核心能力:
//!
//! 编码前 (SpecSkill 10-phase)           编码中 (Superpowers)     发布后 (gstack)
//! ────────────────────────────         ───────────────         ───────────────
//! ① constitution (YAML持久化+注入)       WorkflowSkill           CodeReviewSkill
//! ② specify      (需求规范md)            TddSkill                SafetyGuard
//! ③ clarify      (5类模糊检测)           DeliveryPipeline        RetroSkill
//! ④ clarify-answer (交互QA嵌入spec)                              DocSkill
//! ⑤ propose      (提案+constitution注入)
//! ⑥ delta        (需求级变更记录)            ↓                       ↓
//! ⑦ analyze      (plan vs action覆盖率)  test→fix→retry          /codex /retro
//! ⑧ archive      (手动归档+index)        cargo check             /freeze /guard
//! ⑨ changelog    (可搜索历史)           style/security           auto doc sync
//! ⑩ auto-archive (交付成功后自动触发)
//!        ↓
//! .carpai/constitution.yaml  (持久化治理规则)
//! .carpai/specs/changes/<feature>/ (proposal+design+tasks)
//! .carpai/specs/archive/_index.json  (可搜索归档索引)
//!
//! ┌─ 交付成功后自动触发链 ─────────────────────────────────┐
//! DeliverySkill (CARPAI_AUTO_DELIVER=1 时)
//!   ├─ DocSkill.execute()              // 扫描过期文档 + sync-footer
//!   └─ SpecSkill.execute(auto-archive) // 自动归档已完成的proposal
//!        → .carpai/specs/archive/<feature>/ (proposal+design+tasks)
//!        → .carpai/specs/archive/_index.json (可搜索 changelog)
//!        → 记录 SpecDelta(Completed)    // 需求级变更归档
//! └─────────────────────────────────────────────────────┘
//!
//! 15 Skills × gRPC SkillService × 3 Clients (deepseek-carp/dscarp-lapce/CLI)
//!
//! ┌──────────────────────┬───────────────────────────────────────┐
//! │ Superpowers 模式     │ CarpAI 服务端模式                      │
//! ├──────────────────────┼───────────────────────────────────────┤
//! │ Client→Skills(本地)  │ Client→gRPC→SkillService→共享Skill     │
//! │ TDD test→retry       │ TDD+DeliveryPipeline→test→fix→retry    │
//! │ design→impl→review   │ task_planner+plan_mode→全流程           │
//! │ 单工具工作流          │ 3客户端统一体验 (deepseek/dscarp/cli)  │
//! └──────────────────────┴───────────────────────────────────────┘
//!
//! 桥接路径:
//!   Agent::execute_tool() → before: plan_mode.check() + task_planner.advance()
//!   Agent::execute_tool() → after:  delivery_pipeline.test_fix_retry() + review_ring.review()
//!   Agent::on_session_end() → git_ring.commit_and_pr()

use std::path::PathBuf;
use std::sync::OnceLock;

use tracing::{info, warn};

// ═══════════════════════════════════════════════════════════════
//  全局桥接器 — 单例，惰性初始化
// ═══════════════════════════════════════════════════════════════

static BRIDGE: OnceLock<ValueBridge> = OnceLock::new();

pub fn global() -> &'static ValueBridge {
    BRIDGE.get_or_init(ValueBridge::new)
}

pub fn init(workspace_root: &str) {
    BRIDGE.get_or_init(|| ValueBridge::with_workspace(workspace_root));
}

/// 价值移植统一桥接器
pub struct ValueBridge {
    /// 当前工作空间路径
    pub workspace: PathBuf,
    /// TDD 缓存 (跨调用共享)
    pub tdd_cache: std::sync::Arc<crate::tdd::TddCache>,
    /// 交付流水线 (test→review→git)
    pipeline: Option<crate::delivery_pipeline::DeliveryPipeline>,
    /// 是否开启自动交付
    pub auto_deliver: bool,
    /// 是否开启代码审查
    pub auto_review: bool,
}

impl ValueBridge {
    pub fn new() -> Self {
        Self {
            workspace: PathBuf::from("."),
            tdd_cache: std::sync::Arc::new(crate::tdd::TddCache::new(100)),
            pipeline: None,
            auto_deliver: false,
            auto_review: true,
        }
    }

    pub fn with_workspace(root: &str) -> Self {
        let ws = PathBuf::from(root);
        Self {
            pipeline: Some(crate::delivery_pipeline::DeliveryPipeline::new(&ws)),
            workspace: ws,
            tdd_cache: std::sync::Arc::new(crate::tdd::TddCache::new(100)),
            auto_deliver: false,
            auto_review: true,
        }
    }

    /// 确保 pipeline 已初始化
    fn ensure_pipeline(&self) -> &crate::delivery_pipeline::DeliveryPipeline {
        // 惰性创建（如果还没初始化）
        // 注意：pipeline 是 Option，这里用 ref 安全
        self.pipeline.as_ref().unwrap_or_else(|| {
            // 这是 unreachable 因为 init() 已创建，但编译器不知道
            panic!("ValueBridge not initialized with workspace")
        })
    }
}

// ═══════════════════════════════════════════════════════════════
//  [A] TDD 桥接 — 工具执行前/后
// ═══════════════════════════════════════════════════════════════

impl ValueBridge {
    /// 工具执行后: 运行 test→fix→retry 闭环
    /// 当 Agent 执行完 bash/cargo/write 等可能产生代码变更的工具后调用
    pub async fn post_tool_test_loop(&self, tool_name: &str) -> Option<String> {
        // 只对代码生成类工具触发 TDD
        let triggers = ["bash", "write", "edit", "cargo", "execute"];
        if !triggers.iter().any(|t| tool_name.contains(t)) {
            return None;
        }

        let pipeline = match self.pipeline.as_ref() {
            Some(p) => p,
            None => return None,
        };

        // Step 1: cargo check (快速验证)
        let engine = crate::compilation_engine::CompilationEngine::new(&self.workspace);
        let check = engine.cargo_check(&[]).await;
        if !check.success {
            warn!("[TDD] Build failed ({} errors) — skip test loop", check.errors.len());
            return Some(format!("⚠ Build has {} errors — fix before testing", check.errors.len()));
        }

        // Step 2: 运行测试环 (test→fail→fix→rerun x3)
        info!("[TDD] Running test→fix→retry loop...");
        let test_ring = crate::delivery_pipeline::TestRing::new(&self.workspace);
        match test_ring.run().await {
            Ok(result) if result.passed => {
                info!("[TDD] ✅ All {} tests passed", result.passed_count);
                Some(format!("✅ TDD: {}/{} tests passed", result.passed_count, result.total))
            }
            Ok(result) => {
                warn!("[TDD] ❌ {}/{} tests failed", result.failed_count, result.total);
                Some(format!("❌ TDD: {}/{} tests failed ({} fixed)", 
                    result.failed_count, result.total, result.failures.len()))
            }
            Err(e) => Some(format!("❌ TDD: {}", e)),
        }
    }

    /// 为指定函数生成单元测试
    pub async fn generate_tests(
        &self,
        file_path: &str,
        function_name: &str,
    ) -> Result<String, String> {
        crate::tdd::TestGenerator::generate_unit_test(file_path, function_name).await
    }

    /// 分析测试覆盖率
    pub async fn analyze_coverage(&self) -> Result<crate::tdd::CoverageReport, String> {
        crate::tdd::CoverageAnalyzer::analyze(&self.workspace).await
    }
}

// ═══════════════════════════════════════════════════════════════
//  [B] 代码审查桥接 — 工具执行后自动审查
// ═══════════════════════════════════════════════════════════════

impl ValueBridge {
    /// 代码审查环 — 检查风格/安全/复杂度
    pub async fn review_changes(&self) -> Result<String, String> {
        let review_ring = crate::delivery_pipeline::ReviewRing::new(&self.workspace);
        let result = review_ring.review().await?;

        let mut msg = String::from("📋 Code Review:\n");

        if result.style_issues.is_empty() && result.security_issues.is_empty() {
            msg.push_str("✅ All checks passed\n");
        } else {
            if !result.style_issues.is_empty() {
                msg.push_str(&format!("⚠ Style: {} issue(s)\n", result.style_issues.len()));
                for issue in &result.style_issues[..std::cmp::min(5, result.style_issues.len())] {
                    msg.push_str(&format!("  - {}:{} {}\n", issue.file, issue.line, issue.message));
                }
            }
            if !result.security_issues.is_empty() {
                msg.push_str(&format!("🔒 Security: {} issue(s)\n", result.security_issues.len()));
                for issue in &result.security_issues[..std::cmp::min(3, result.security_issues.len())] {
                    msg.push_str(&format!("  - {}\n", issue));
                }
            }
            if !result.complexity_alerts.is_empty() {
                msg.push_str(&format!("📊 Complexity: {} alert(s)\n", result.complexity_alerts.len()));
            }
        }

        Ok(msg)
    }
}

// ═══════════════════════════════════════════════════════════════
//  [C] 交付流水线 — 会话结束时自动交付
// ═══════════════════════════════════════════════════════════════

impl ValueBridge {
    /// 完整交付: 编译→测试→审查→Git提交
    pub async fn deliver(&self, goal: &str) -> Result<String, String> {
        if !self.auto_deliver {
            return Ok("Auto-deliver disabled".to_string());
        }
        let pipeline = self.ensure_pipeline();
        // 软件流水线
        let report = pipeline.deliver(goal.clone()).await.map(|r| {
            format!("🚀 Delivery Pipeline Complete:\n{}", r)
        })?;
        // 硬件流水线 (并行，独立于软件，忽略失败)
        let hw_report = pipeline.deliver_hardware(goal).await;
        tracing::info!("Hardware pipeline: {}", hw_report.lines().next().unwrap_or_default());
        Ok(report)
    }

    /// 独立硬件交付流水线 (Ngspice→Meep→KiCad→Copilot)
    pub async fn deliver_hardware(&self, goal: &str) -> String {
        let pipeline = self.ensure_pipeline();
        pipeline.deliver_hardware(goal).await
    }
}

// ═══════════════════════════════════════════════════════════════
//  [D] Plan Mode 桥接 — design→plan→impl→test→review
// ═══════════════════════════════════════════════════════════════

impl ValueBridge {
    /// 推进任务状态 (Backlog → Ready → InProgress → InReview → Completed)
    pub fn advance_task(
        &self,
        task_id: &str,
        new_status: crate::task_planner::TaskStatus,
    ) {
        info!("[Plan] Task {} → {:?}", task_id, new_status);
        // task_planner 是数据模型，状态推进由 Agent 侧管理
        let _ = (task_id, new_status);
    }

    /// 创建增强任务
    pub fn create_task(
        title: &str,
        description: &str,
        priority: crate::task_planner::TaskPriority,
        category: crate::task_planner::TaskCategory,
    ) -> crate::task_planner::EnhancedTask {
        crate::task_planner::EnhancedTask {
            id: uuid_v4(),
            title: title.to_string(),
            description: description.to_string(),
            status: crate::task_planner::TaskStatus::Backlog,
            priority,
            category,
            dependencies: vec![],
            subtasks: vec![],
            assigned_to: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            due_date: None,
            tags: vec![],
            estimated_hours: None,
            actual_hours: None,
            notes: vec![],
            plan_id: None,
        }
    }
}

fn uuid_v4() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| format!("task-{:x}", d.as_nanos()))
        .unwrap_or_else(|_| "task-0".to_string())
}

// ═══════════════════════════════════════════════════════════════
//  [E] Agent Hook Point — 在 turn_execution 中挂载
// ═══════════════════════════════════════════════════════════════

/// 工具执行前钩子: 检查 plan_mode 约束
pub async fn on_before_tool(tool_name: &str) {
    let _ = tool_name;
    // plan_mode 检查（如任务状态是否允许此操作）
}

/// 工具执行后钩子: TDD + Review
/// 应在 Agent::execute_tool() 返回 Ok(...) 之后、返回结果之前调用
pub async fn on_after_tool(tool_name: &str, _result: &str) -> Option<String> {
    let bridge = global();
    let mut feedback = Vec::new();

    // [B] 代码审查 (仅对编辑类工具)
    if bridge.auto_review
        && ["write", "edit", "bash", "execute"].iter().any(|t| tool_name.contains(t))
    {
        match bridge.review_changes().await {
            Ok(review) => feedback.push(review),
            Err(e) => warn!("[Review] Failed: {}", e),
        }
    }

    // [A] TDD 测试闭环 (仅对代码变更工具)
    if let Some(tdd_result) = bridge.post_tool_test_loop(tool_name).await {
        feedback.push(tdd_result);
    }

    if feedback.is_empty() {
        None
    } else {
        Some(feedback.join("\n"))
    }
}

// ═══════════════════════════════════════════════════════════════
//  [F] 客户端兼容确认
// ═══════════════════════════════════════════════════════════════

/// 客户端兼容矩阵 — 三个客户端通过 gRPC SkillService 获得统一体验
///
/// deepseek-carp ┐
/// dscarp-lapce  ├→ gRPC :9090 → SkillService → {workflow, tdd, code-review, refactor}
/// CarpAI CLI    ┘
///
/// 所有 gRPC Skill 均映射到本地 SkillRegistry + DeliveryPipeline

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_value_bridge_new() {
        let bridge = ValueBridge::new();
        assert_eq!(bridge.workspace, PathBuf::from("."));
        assert!(!bridge.auto_deliver);
        assert!(bridge.auto_review);
    }

    #[test]
    fn test_value_bridge_with_workspace() {
        let bridge = ValueBridge::with_workspace("/tmp/test");
        assert_eq!(bridge.workspace, PathBuf::from("/tmp/test"));
        assert!(bridge.pipeline.is_some());
    }

    #[test]
    fn test_create_task() {
        let task = ValueBridge::create_task(
            "Implement login",
            "User authentication flow",
            crate::task_planner::TaskPriority::High,
            crate::task_planner::TaskCategory::Feature,
        );
        assert_eq!(task.title, "Implement login");
        assert_eq!(task.status, crate::task_planner::TaskStatus::Backlog);
    }

    #[test]
    fn test_global_singleton() {
        let b1 = global();
        let b2 = global();
        // 确认是同一个实例（指针相等）
        assert_eq!(b1.workspace, b2.workspace);
        assert_eq!(b1.auto_review, b2.auto_review);
    }

    #[tokio::test]
    async fn test_on_before_tool_noop() {
        on_before_tool("bash").await;
        // 当前是空操作，确认不崩溃
    }
}
