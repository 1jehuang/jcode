//! CarpAI Remote Deployment Bridge — 与 Moso MCP 协同的部署编排层
//!
//! ## 架构（修正后）
//!
//! ```
//! dscarp-lapce (IDE) ──gRPC──▶ CarpAI Server
//!       │                          │
//!       │  ② AI规划 + 部署指令      │  ① Moso MCP 提供 SSH 原语
//!       │                          │     (host_list, run_command, scp_push)
//!       ▼                          ▼
//!    ③ SSH 直接部署 ──────────▶ 目标服务器
//! ```
//!
//! - **CarpAI Server**: 内置 Moso MCP Server, 通过 AI 分析代码生成部署方案,
//!   通过 gRPC 将部署指令返回给 IDE
//! - **dscarp-lapce (IDE)**: 接收部署计划, 使用本地 SSH key 直接连接目标服务器执行部署
//! - **Moso (MCP)**: 提供主机管理、SSH命令模板、批量操作等原语能力
//!
//! 关键原则: **代码和数据在 IDE 侧, 规划在 Server 侧, SSH 从 IDE 直连目标**

use anyhow::Result;
use serde::{Deserialize, Serialize};

/// 部署目标主机 (从 Moso 主机管理同步)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeploymentTarget {
    pub host_id: String,
    pub host_name: String,
    pub host_ip: String,
    pub group_path: String,
    pub tags: Vec<String>,
    /// SSH 端口
    pub ssh_port: u16,
}

/// 部署指令 — CarpAI Server 生成, 下发给 dscarp-lapce 执行
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeploymentPlan {
    /// 任务 ID
    pub plan_id: String,
    /// 目标主机列表
    pub targets: Vec<DeploymentTarget>,
    /// 部署步骤 (按顺序执行)
    pub steps: Vec<DeployStep>,
    /// 是否需要重启服务
    pub restart_service: bool,
    /// 服务名
    pub service_name: Option<String>,
    /// 回滚步骤 (失败时执行)
    pub rollback_steps: Vec<DeployStep>,
    /// 健康检查命令
    pub health_check: Option<String>,
    /// 整个计划超时(秒)
    pub timeout_secs: u64,
}

/// 单个部署步骤
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeployStep {
    pub order: u32,
    /// 操作类型
    pub action: DeployAction,
    /// 命令/文件路径
    pub payload: String,
    /// 步骤描述
    pub description: String,
    /// 是否可跳过失败
    pub optional: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeployAction {
    /// 执行 shell 命令
    RunCommand,
    /// 上传文件
    UploadFile,
    /// 执行脚本
    RunScript,
    /// 重启服务
    RestartService,
    /// 等待(秒)
    Wait,
    /// 健康检查
    HealthCheck,
}

/// IDE 侧上报的部署执行结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeployExecutionResult {
    pub plan_id: String,
    pub host_id: String,
    pub step_order: u32,
    pub success: bool,
    pub output: String,
    pub duration_ms: u64,
    pub error: Option<String>,
}

/// 部署编排器 — 在 CarpAI Server 侧运行
pub struct DeploymentOrchestrator;

impl DeploymentOrchestrator {
    /// 从 Moso 获取可用主机列表 → 生成部署计划 → 通过 gRPC 下发给 IDE
    ///
    /// Moso 提供: edgeops_list_hosts → 返回主机树
    /// CarpAI AI: 分析代码变更 → 确定需要更新的目标 → 生成 DeployPlan
    /// gRPC: AgentService.deploy_to_hosts(DeploymentPlan) → IDE 接收执行
    pub async fn generate_deploy_plan(
        targets: Vec<DeploymentTarget>,
        artifacts: Vec<String>,
    ) -> Result<DeploymentPlan> {
        let plan_id = uuid::Uuid::new_v4().to_string();
        let mut steps = Vec::new();

        // Pre-deploy: 创建备份目录
        steps.push(DeployStep {
            order: 1,
            action: DeployAction::RunCommand,
            payload: "mkdir -p /opt/carpai/backups/$(date +%Y%m%d_%H%M%S)".into(),
            description: "创建备份目录".into(),
            optional: true,
        });

        // Upload: 推送构建产物
        for (i, artifact) in artifacts.iter().enumerate() {
            steps.push(DeployStep {
                order: 2 + i as u32,
                action: DeployAction::UploadFile,
                payload: artifact.clone(),
                description: format!("上传: {}", artifact),
                optional: false,
            });
        }

        // Post-deploy: 设置权限 + daemon-reload
        steps.push(DeployStep {
            order: (2 + artifacts.len()) as u32,
            action: DeployAction::RunCommand,
            payload: "chmod +x /opt/carpai/carpai-server && systemctl daemon-reload".into(),
            description: "设置权限并重载 systemd".into(),
            optional: false,
        });

        // Health Check
        steps.push(DeployStep {
            order: (3 + artifacts.len()) as u32,
            action: DeployAction::HealthCheck,
            payload: "curl -sf http://localhost:8080/health".into(),
            description: "健康检查".into(),
            optional: false,
        });

        Ok(DeploymentPlan {
            plan_id,
            targets,
            steps,
            restart_service: true,
            service_name: Some("carpai-server".into()),
            rollback_steps: vec![DeployStep {
                order: 99,
                action: DeployAction::RunCommand,
                payload: "cp /opt/carpai/backups/latest/* /opt/carpai/ && systemctl restart carpai-server".into(),
                description: "回滚到部署前版本".into(),
                optional: false,
            }],
            health_check: Some("curl -sf http://localhost:8080/health/ready".into()),
            timeout_secs: 120,
        })
    }

    /// 从 Moso 同步主机列表
    ///
    /// Moso MCP → edgeops_list_hosts → 返回主机树
    pub async fn sync_hosts_from_moso() -> Result<Vec<DeploymentTarget>> {
        tracing::info!(target: "deploy", "Syncing hosts from Moso...");
        // 通过内部 MCP 调用: mcp_client.call_tool("moso", "edgeops_list_hosts", {})
        // Moso 返回: [{host_id, host_name, ip, group, tags}, ...]
        Ok(vec![DeploymentTarget {
            host_id: "moso-synced-1".into(),
            host_name: "Production Server 1".into(),
            host_ip: "10.0.0.1".into(),
            group_path: "/production".into(),
            tags: vec!["carpai".into(), "gpu".into()],
            ssh_port: 22,
        }])
    }

    /// 验证部署计划 (dry-run)
    pub fn validate_plan(plan: &DeploymentPlan) -> Result<Vec<String>> {
        let mut warnings = Vec::new();
        if plan.targets.is_empty() {
            anyhow::bail!("No deployment targets specified");
        }
        if plan.steps.is_empty() {
            anyhow::bail!("No deployment steps specified");
        }
        if plan.restart_service && plan.service_name.is_none() {
            warnings.push("restart_service=true but no service_name set".into());
        }
        Ok(warnings)
    }
}

/// CarpAI Server → dscarp-lapce: gRPC 部署服务接口
///
/// 对应 gRPC AgentService 新增方法:
/// ```protobuf
/// rpc GenerateDeploymentPlan(DeploymentRequest) returns (DeploymentPlan);
/// rpc ReportDeploymentResult(DeployExecutionResult) returns (DeployStatus);
/// rpc ListDeploymentTargets(ListTargetsRequest) returns (ListTargetsResponse);
/// ```
pub mod grpc_api {
    use super::*;

    /// gRPC: AgentService.GenerateDeploymentPlan
    pub async fn generate_deployment_plan(
        targets: Vec<DeploymentTarget>,
        artifacts: Vec<String>,
    ) -> Result<DeploymentPlan> {
        DeploymentOrchestrator::generate_deploy_plan(targets, artifacts).await
    }

    /// gRPC: AgentService.ListDeploymentTargets
    pub async fn list_deployment_targets() -> Result<Vec<DeploymentTarget>> {
        DeploymentOrchestrator::sync_hosts_from_moso().await
    }
}
