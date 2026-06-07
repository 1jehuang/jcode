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
#[derive(Debug, Default)]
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
        let skill_names: Vec<String> = skills.iter().map(|s| s.name.clone()).collect();
        
        tracing::info!(
            count = skills.len(),
            elapsed_ms = start.elapsed().as_millis() as u64,
            "SkillService: listed {} skills",
            skills.len()
        );

        Ok(Response::new(ListSkillsResponse {
            skills,
            total_count: skill_names.len() as u32,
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
                // 结构化工作流: 返回阶段指令给客户端执行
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
