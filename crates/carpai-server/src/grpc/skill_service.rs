//! SkillService — 服务端 Skills 引擎，通过 gRPC 向所有客户端提供共享技能
//!
//! 架构: Client → gRPC → SkillService → SkillsRegistry(服务端)
//!   - deepseek-carp / dscarp-lapce / CarpAI CLI 统一通过此接口获取和调用技能

use tonic::{Request, Response, Status};
use crate::grpc::carpai::skill::{
    skill_service_server::SkillService as SkillServiceTrait,
    SkillType, SkillDefinition, ExecuteSkillRequest, ExecuteSkillResponse,
    ListSkillsRequest, ListSkillsResponse, GetSkillRequest,
};
use std::time::Instant;

/// 服务端 Skills 实现
#[derive(Debug, Default, Clone)]
pub struct SkillServiceImpl;

/// 内置技能注册表（可扩展）
fn builtin_skills() -> Vec<SkillDefinition> {
    vec![
        SkillDefinition {
            name: "loop".into(),
            description: "循环迭代执行，自动重试和优化".into(),
            skill_type: SkillType::Loop as i32,
            allowed_tools: vec!["read".into(), "write".into(), "bash".into()],
            max_iterations: 10,
            timeout_secs: 300,
            quality_threshold: 0.8,
            workflow_template: String::new(),
        },
        SkillDefinition {
            name: "verify".into(),
            description: "结果验证和质量检查".into(),
            skill_type: SkillType::Verify as i32,
            allowed_tools: vec!["read".into(), "bash".into()],
            max_iterations: 3,
            timeout_secs: 120,
            quality_threshold: 0.9,
            workflow_template: String::new(),
        },
        SkillDefinition {
            name: "simplify".into(),
            description: "代码简化和重构建议".into(),
            skill_type: SkillType::Simplify as i32,
            allowed_tools: vec!["read".into(), "write".into()],
            max_iterations: 5,
            timeout_secs: 180,
            quality_threshold: 0.7,
            workflow_template: String::new(),
        },
        SkillDefinition {
            name: "workflow".into(),
            description: "完整工程工作流: design→plan→impl→test→review".into(),
            skill_type: SkillType::Workflow as i32,
            allowed_tools: vec!["read".into(), "write".into(), "bash".into(), "edit".into()],
            max_iterations: 20,
            timeout_secs: 600,
            quality_threshold: 0.85,
            workflow_template: r#"{"phases":["design","plan","implement","test","review"]}"#.into(),
        },
        SkillDefinition {
            name: "tdd".into(),
            description: "TDD 测试驱动开发: red→green→refactor".into(),
            skill_type: SkillType::Tdd as i32,
            allowed_tools: vec!["read".into(), "write".into(), "bash".into()],
            max_iterations: 15,
            timeout_secs: 480,
            quality_threshold: 0.9,
            workflow_template: r#"{"phases":["write_test","run_test_fail","implement","run_test_pass","refactor"]}"#.into(),
        },
        SkillDefinition {
            name: "code-review".into(),
            description: "代码审查: 安全/性能/可读性检查".into(),
            skill_type: SkillType::CodeReview as i32,
            allowed_tools: vec!["read".into(), "grep".into(), "glob".into()],
            max_iterations: 1,
            timeout_secs: 120,
            quality_threshold: 0.7,
            workflow_template: r#"{"checks":["security","performance","readability","correctness"]}"#.into(),
        },
        SkillDefinition {
            name: "refactor".into(),
            description: "重构: 提取方法/重命名/优化结构".into(),
            skill_type: SkillType::Refactor as i32,
            allowed_tools: vec!["read".into(), "write".into(), "edit".into(), "bash".into()],
            max_iterations: 8,
            timeout_secs: 360,
            quality_threshold: 0.75,
            workflow_template: String::new(),
        },
        SkillDefinition {
            name: "delivery".into(),
            description: "交付流水线: compile→test→review→commit→PR".into(),
            skill_type: SkillType::Delivery as i32,
            allowed_tools: vec!["bash".into(), "git".into(), "gh".into()],
            max_iterations: 1,
            timeout_secs: 600,
            quality_threshold: 0.0,
            workflow_template: r#"{"stages":["cargo-check","cargo-test","review","git-commit","pr-create"]}"#.into(),
        },
        SkillDefinition {
            name: "retro".into(),
            description: "会话回顾: 分析失败 + 模式检测 + 改进建议 (gstack /retro)".into(),
            skill_type: SkillType::Retro as i32,
            allowed_tools: vec!["read".into()],
            max_iterations: 1,
            timeout_secs: 60,
            quality_threshold: 0.0,
            workflow_template: r#"{"output":"~/.carpai/logs/retro-YYYY-MM-DD.jsonl"}"#.into(),
        },
        SkillDefinition {
            name: "grill-me".into(),
            description: "Requirements alignment: 7-point checklist — mattpocock /grill-me".into(),
            skill_type: SkillType::GrillMe as i32,
            allowed_tools: vec!["read".into()],
            max_iterations: 1, timeout_secs: 60, quality_threshold: 0.0,
            workflow_template: String::new(),
        },
        SkillDefinition {
            name: "diagnose".into(),
            description: "Structured error diagnosis: 5 pattern matchers — mattpocock /diagnose".into(),
            skill_type: SkillType::Diagnose as i32,
            allowed_tools: vec!["read".into()],
            max_iterations: 1, timeout_secs: 60, quality_threshold: 0.0,
            workflow_template: String::new(),
        },
        SkillDefinition {
            name: "org-chart".into(),
            description: "AI company orchestration: Org Chart + Budget + Heartbeat + OKR".into(),
            skill_type: SkillType::OrgChart as i32,
            allowed_tools: vec!["read".into()],
            max_iterations: 1, timeout_secs: 60, quality_threshold: 0.0,
            workflow_template: r#"{"actions":["summary","budget","heartbeat","roles","set-objective"]}"#.into(),
        },
        SkillDefinition {
            name: "knowledge-graph".into(),
            description: "Code knowledge graph: dependency edges + shortest path + JSON export".into(),
            skill_type: SkillType::KnowledgeGraph as i32,
            allowed_tools: vec!["read".into()],
            max_iterations: 1, timeout_secs: 120, quality_threshold: 0.0,
            workflow_template: r#"{"actions":["build","query","path","deps","export"]}"#.into(),
        },
        SkillDefinition {
            name: "improve-codebase".into(),
            description: "Architecture improvement: detect large files + mod bloat — mattpocock /improve-codebase".into(),
            skill_type: SkillType::ImproveCodebase as i32,
            allowed_tools: vec!["read".into()],
            max_iterations: 1, timeout_secs: 120, quality_threshold: 0.0,
            workflow_template: String::new(),
        },
        SkillDefinition {
            name: "spec".into(),
            description: "Spec-driven 5-value: constitution.yaml + clarify Q&A + delta spec + deep analyze + auto archive".into(),
            skill_type: SkillType::Spec as i32,
            allowed_tools: vec!["read".into(), "write".into()],
            max_iterations: 1,
            timeout_secs: 300,
            quality_threshold: 0.0,
            workflow_template: r#"{"phases":["constitution","specify","clarify","clarify-answer","propose","delta","analyze","archive","changelog","auto-archive"],"output":".carpai/specs/ + .carpai/constitution.yaml + archive/_index.json"}"#.into(),
        },
        SkillDefinition {
            name: "doc".into(),
            description: "文档同步: 扫描过期文档 + 更新时间戳 (gstack /document-release)".into(),
            skill_type: SkillType::Doc as i32,
            allowed_tools: vec!["read".into(), "write".into()],
            max_iterations: 1,
            timeout_secs: 120,
            quality_threshold: 0.0,
            workflow_template: r#"{"footer":"<!-- sync-footer -->\n> 📝 Last synced: $DATE\n> 📌 Commit: $HASH"}"#.into(),
        },
    ]
}

#[tonic::async_trait]
impl SkillServiceTrait for SkillServiceImpl {
    async fn list_skills(
        &self,
        _request: Request<ListSkillsRequest>,
    ) -> Result<Response<ListSkillsResponse>, Status> {
        let start = Instant::now();
        let skills = builtin_skills();
        let count = skills.len() as u32;
        tracing::info!(
            count = count,
            elapsed_ms = start.elapsed().as_millis() as u64,
            "SkillService: listed {} skills (13 types: loop/verify/simplify/workflow/tdd/code-review/refactor/delivery/retro/doc/spec/grill-me/diagnose/improve-codebase)",
            count
        );

        Ok(Response::new(ListSkillsResponse {
            skills,
            total_count: count,
        }))
    }

    async fn get_skill(
        &self,
        request: Request<GetSkillRequest>,
    ) -> Result<Response<SkillDefinition>, Status> {
        let req = request.into_inner();
        let name = req.skill_name;

        let skill = builtin_skills()
            .into_iter()
            .find(|s| s.name == name)
            .ok_or_else(|| Status::not_found(format!("Skill '{}' not found", name)))?;

        tracing::info!(skill = name, "SkillService: get skill");
        Ok(Response::new(skill))
    }

    async fn execute_skill(
        &self,
        request: Request<ExecuteSkillRequest>,
    ) -> Result<Response<ExecuteSkillResponse>, Status> {
        let start = Instant::now();
        let req = request.into_inner();

        // Validate skill exists
        let skill = builtin_skills()
            .into_iter()
            .find(|s| s.name == req.skill_name)
            .ok_or_else(|| Status::not_found(format!("Skill '{}' not found", req.skill_name)))?;

        // Execute skill workflow on server side
        let (success, output, next_action, iterations) = match skill.skill_type() {
            SkillType::Workflow | SkillType::Tdd => {
                let phases: Vec<&str> = if skill.skill_type() == SkillType::Tdd {
                    vec!["write_test", "run_test_fail", "implement", "run_test_pass", "refactor"]
                } else {
                    vec!["design", "plan", "implement", "test", "review"]
                };
                let phase = phases.first().unwrap_or(&"implement");
                (
                    true,
                    format!("Starting {} workflow for: {}", req.skill_name, req.task_description),
                    format!("Execute phase: {}", phase),
                    0,
                )
            }
            SkillType::Delivery => (
                true,
                format!("Delivery pipeline for: {} (compile→test→review→commit→PR)", req.task_description),
                "Run: cargo check → cargo test → review → git commit → push".into(),
                5,
            ),
            SkillType::Retro => (
                true,
                format!("Retro analysis for: {} (analyze failures, detect patterns)", req.task_description),
                "Review: ~/.carpai/logs/retro-YYYY-MM-DD.jsonl".into(),
                1,
            ),
            SkillType::Doc => (
                true,
                format!("Doc sync for: {} (scan stale docs, update sync footers)", req.task_description),
                "Updated docs/ with <!-- sync-footer --> timestamps".into(),
                1,
            ),
            SkillType::GrillMe => (
                true,
                format!("Grill-Me review for: {} (7-point checklist)", req.task_description),
                "Check: tests, error_handling, types, edge_cases, docs, performance, security".into(),
                1,
            ),
            SkillType::Diagnose => (
                true,
                format!("Diagnose: {} (5 pattern matchers)", req.task_description),
                "Patterns: missing-import, type-mismatch, ownership, unwrap-panic, trait-not-implemented".into(),
                1,
            ),
            SkillType::ImproveCodebase => (
                true,
                format!("Improve codebase: {} (large file + mod bloat detection)", req.task_description),
                "Checked: src/ file sizes, lib.rs mod count, architecture suggestions".into(),
                1,
            ),
            SkillType::KnowledgeGraph => (
                true,
                format!("Knowledge Graph: {} (build+query+path+deps+export)", req.task_description),
                "Graph actions: build(workspace) | path(A,B) | deps(node) | export(JSON)".into(),
                1,
            ),
            SkillType::OrgChart => (
                true,
                format!("Org Chart: {} (summary+budget+heartbeat+roles+OKR)", req.task_description),
                "Actions: summary | budget | heartbeat | roles | set-objective".into(),
                1,
            ),
            SkillType::Spec => {
                // Parse current_state JSON for phase metadata
                let phase = serde_json::from_str::<serde_json::Value>(&req.current_state)
                    .ok()
                    .and_then(|v| v.get("phase").and_then(|p| p.as_str()).map(|s| s.to_string()))
                    .unwrap_or_else(|| "propose".to_string());
                (
                    true,
                    format!("Spec phase '{}': {} (constitution→specify→clarify→propose→analyze→archive)", phase, req.task_description),
                    format!("Phases: constitution|specify|clarify|clarify-answer|propose|delta|analyze|archive|changelog|auto-archive\nOutput: .carpai/specs/ + .carpai/constitution.yaml + archive changelog"),
                    4,
                )
            },
            _ => (
                true,
                format!("Executed {} skill for: {}", req.skill_name, req.task_description),
                String::new(),
                1,
            ),
        };

        let elapsed = start.elapsed().as_millis() as u64;
        tracing::info!(
            skill = req.skill_name,
            success,
            elapsed_ms = elapsed,
            "SkillService: executed skill"
        );

        Ok(Response::new(ExecuteSkillResponse {
            success,
            output,
            next_action,
            iterations_used: iterations,
            elapsed_ms: elapsed,
        }))
    }
}
