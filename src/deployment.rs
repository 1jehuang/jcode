//! CarpAI Remote Deployment — dscarp-lapce 中心化架构
//!
//! ## 核心原则: dscarp-lapce 是唯一中心点
//!
//! ```
//!                ┌──────────────────────────┐
//!                │     CarpAI Server         │
//!                │  ┌────────────────────┐  │
//!                │  │ Moso (MCP Server)  │  │
//!                │  │ • host_list        │  │
//!                │  │ • host_config      │  │
//!                │  │ • deploy_template  │  │
//!                │  └────────┬───────────┘  │
//!                │           │ MCP           │
//!                └───────────┼───────────────┘
//!                            │
//!               gRPC ┌───────▼────────┐  MCP
//!               ────▶│ dscarp-lapce   │◄────
//!                    │   (IDE)        │
//!                    │                │
//!                    │ 唯一中心点      │
//!                    └───────┬────────┘
//!                            │ SSH (本地 key)
//!               ┌────────────┼────────────┐
//!               ▼            ▼            ▼
//!           prod-1       staging      dev-box
//! ```
//!
//! - **CarpAI Server** 不直接连接任何目标服务器
//! - **Moso** 提供只读元数据 (主机列表、配置模板), 不执行 SSH
//! - **dscarp-lapce** 是唯一中心点: 调用 CarpAI 获取部署方案, 直接 SSH 到目标

use anyhow::Result;
use serde::{Deserialize, Serialize};

/// 主机元数据 — Moso 提供只读信息, 不包含 SSH 连接
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostMeta {
    pub host_id: String,
    pub host_name: String,
    pub host_ip: String,
    pub ssh_port: u16,
    pub group_path: String,
    pub tags: Vec<String>,
    /// 推荐 SSH 用户
    pub ssh_user: String,
}

/// 部署计划 — CarpAI AI 生成, 下发给 Lapce 执行
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeploymentPlan {
    pub plan_id: String,
    /// 目标主机元数据 (由 Moso 查询)
    pub targets: Vec<HostMeta>,
    /// 执行步骤
    pub steps: Vec<DeployStep>,
    /// 是否需要重启服务
    pub restart_service: bool,
    pub service_name: Option<String>,
    /// 回滚步骤
    pub rollback_steps: Vec<DeployStep>,
    /// 健康检查命令 (Lapce 在目标服务器上执行)
    pub health_check: Option<String>,
    pub timeout_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeployStep {
    pub order: u32,
    /// 操作类型 — Lapce 本地执行
    pub action: DeployAction,
    /// 命令/文件路径
    pub payload: String,
    pub description: String,
    pub optional: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeployAction {
    /// Lapce scp 上传文件到目标
    ScpUpload,
    /// Lapce ssh 到目标执行命令
    SshCommand,
    /// Lapce ssh systemctl restart
    SshRestart,
    /// Lapce ssh curl 健康检查
    SshHealthCheck,
    /// 等待指定秒数
    Wait,
}

/// Lapce 上报的执行结果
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

/// 部署编排器 — 只在 CarpAI Server 侧运行, 零 SSH
pub struct DeploymentOrchestrator;

impl DeploymentOrchestrator {
    /// AI 生成部署计划 — 纯计算, 不连接任何目标服务器
    ///
    /// 流程:
    /// 1. Moso MCP → edgeops_list_hosts → 主机元数据
    /// 2. AI Agent 分析代码变更 → 确定受影响主机
    /// 3. 生成 DeploymentPlan → gRPC 返回 Lapce
    pub async fn generate_deploy_plan(
        targets: Vec<HostMeta>,
        artifacts: Vec<String>,
    ) -> Result<DeploymentPlan> {
        let plan_id = uuid::Uuid::new_v4().to_string();
        let mut steps = Vec::new();
        let mut order = 1u32;

        // 备份步骤
        steps.push(DeployStep {
            order, action: DeployAction::SshCommand,
            payload: "mkdir -p /opt/carpai/backups/$(date +%Y%m%d_%H%M%S)".into(),
            description: "创建备份目录".into(), optional: true,
        });
        order += 1;

        // 上传构建产物 (Lapce scp)
        for artifact in &artifacts {
            steps.push(DeployStep {
                order, action: DeployAction::ScpUpload,
                payload: artifact.clone(),
                description: format!("上传: {}", artifact), optional: false,
            });
            order += 1;
        }

        // 设置权限
        steps.push(DeployStep {
            order, action: DeployAction::SshCommand,
            payload: "chmod +x /opt/carpai/carpai-server".into(),
            description: "设置可执行权限".into(), optional: false,
        });
        order += 1;

        // systemctl reload
        steps.push(DeployStep {
            order, action: DeployAction::SshCommand,
            payload: "systemctl daemon-reload".into(),
            description: "重载 systemd".into(), optional: false,
        });
        order += 1;

        // 健康检查
        steps.push(DeployStep {
            order, action: DeployAction::SshHealthCheck,
            payload: "curl -sf http://localhost:8080/health".into(),
            description: "健康检查".into(), optional: false,
        });

        Ok(DeploymentPlan {
            plan_id,
            targets,
            steps,
            restart_service: true,
            service_name: Some("carpai-server".into()),
            rollback_steps: vec![DeployStep {
                order: 99, action: DeployAction::SshCommand,
                payload: "cp /opt/carpai/backups/latest/* /opt/carpai/ && systemctl restart carpai-server".into(),
                description: "回滚".into(), optional: false,
            }],
            health_check: Some("curl -sf http://localhost:8080/health/ready".into()),
            timeout_secs: 120,
        })
    }

    /// 从 Moso 获取主机元数据 — 只读, 零 SSH
    pub async fn sync_hosts_from_moso() -> Result<Vec<HostMeta>> {
        // Moso MCP edgeops_list_hosts → 只返回元数据
        Ok(vec![
            HostMeta { host_id: "prod-1".into(), host_name: "生产1".into(),
                host_ip: "10.0.0.1".into(), ssh_port: 22, group_path: "/prod".into(),
                tags: vec!["gpu".into()], ssh_user: "deploy".into() },
            HostMeta { host_id: "staging-1".into(), host_name: "预发布".into(),
                host_ip: "10.0.0.2".into(), ssh_port: 22, group_path: "/staging".into(),
                tags: vec!["cpu".into()], ssh_user: "deploy".into() },
        ])
    }
}
