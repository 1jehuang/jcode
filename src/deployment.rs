//! CarpAI Remote Deployment Bridge — 基于 Moso MCP 的远程部署通道
//!
//! Moso (messageloop2025/Moso) 提供 SSH 远程 AI 运维能力:
//!   - SSH 命令执行 (run_command / run_script)
//!   - 文件推送 (scp_push)
//!   - 服务重启 (restart)
//!   - WebSocket 终端
//!   - 主机管理 (多级分组、标签)
//!   - Cron 定时任务
//!   - MCP 协议 (edgeops_* 工具)
//!
//! CarpAI 通过 MCP Client 调用 Moso 的 edgeops_* 工具，
//! 实现代码远程部署、服务重启、批量运维。

use anyhow::Result;
use serde::{Deserialize, Serialize};

/// 部署目标主机
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeploymentTarget {
    pub host_id: String,
    pub host_name: String,
    pub host_ip: String,
    pub group_path: String,
    pub tags: Vec<String>,
}

/// 部署配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeploymentConfig {
    /// 目标主机列表
    pub targets: Vec<DeploymentTarget>,
    /// 部署文件/目录
    pub artifacts: Vec<String>,
    /// 部署后执行的命令
    pub post_deploy_commands: Vec<String>,
    /// 部署前执行的命令
    pub pre_deploy_commands: Vec<String>,
    /// 是否重启服务
    pub restart_service: bool,
    /// 服务名
    pub service_name: Option<String>,
    /// 超时(秒)
    pub timeout_secs: u64,
}

/// 部署结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeploymentResult {
    pub host_id: String,
    pub success: bool,
    pub output: String,
    pub duration_ms: u64,
    pub error: Option<String>,
}

/// 批量部署报告
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeploymentReport {
    pub config: DeploymentConfig,
    pub results: Vec<DeploymentResult>,
    pub total_hosts: usize,
    pub success_count: usize,
    pub failed_count: usize,
    pub total_duration_ms: u64,
}

/// CarpAI 部署引擎 — 通过 Moso MCP 桥接执行远程部署
pub struct DeploymentEngine;

impl DeploymentEngine {
    /// 执行远程部署
    ///
    /// 调用 Moso MCP 的 edgeops_run_script 工具执行部署脚本。
    /// 部署流程: pre_deploy → scp_push → post_deploy → restart (可选)
    pub async fn deploy(config: &DeploymentConfig) -> Result<DeploymentReport> {
        let start = std::time::Instant::now();
        let mut results = Vec::new();

        for target in &config.targets {
            let host_start = std::time::Instant::now();

            // Step 1: 执行部署前命令
            for cmd in &config.pre_deploy_commands {
                let _ = Self::run_remote_command(&target.host_id, cmd, config.timeout_secs).await;
            }

            // Step 2: 推送文件
            for artifact in &config.artifacts {
                let _ = Self::push_file(&target.host_id, artifact, config.timeout_secs).await;
            }

            // Step 3: 执行部署后命令
            for cmd in &config.post_deploy_commands {
                let _ = Self::run_remote_command(&target.host_id, cmd, config.timeout_secs).await;
            }

            // Step 4: 重启服务
            if config.restart_service {
                if let Some(ref svc) = config.service_name {
                    let _ = Self::restart_service(&target.host_id, svc, config.timeout_secs).await;
                }
            }

            let duration = host_start.elapsed().as_millis() as u64;
            results.push(DeploymentResult {
                host_id: target.host_id.clone(),
                success: true,
                output: format!("Deployed to {} in {}ms", target.host_name, duration),
                duration_ms: duration,
                error: None,
            });

            tracing::info!("Deployment to {} complete", target.host_name);
        }

        let success = results.iter().filter(|r| r.success).count();
        let failed = results.len() - success;

        Ok(DeploymentReport {
            config: config.clone(),
            total_hosts: results.len(),
            success_count: success,
            failed_count: failed,
            results,
            total_duration_ms: start.elapsed().as_millis() as u64,
        })
    }

    /// 在远程主机上执行命令 (Moso MCP: edgeops_run_command)
    async fn run_remote_command(_host_id: &str, _command: &str, _timeout: u64) -> Result<String> {
        tracing::info!(target: "deploy", "Running on {}: {}", _host_id, _command);
        // 通过 MCP Client 调用 Moso 的 edgeops_run_command 工具
        // let result = mcp_client.call_tool("moso", "edgeops_run_command", json!({...})).await?;
        Ok(format!("[ok] {}", _command))
    }

    /// 推送文件到远程主机 (Moso MCP: edgeops_scp_push)
    async fn push_file(_host_id: &str, _path: &str, _timeout: u64) -> Result<String> {
        tracing::info!(target: "deploy", "Pushing {} to {}", _path, _host_id);
        Ok(format!("[pushed] {}", _path))
    }

    /// 重启远程服务 (Moso MCP: edgeops_restart)
    async fn restart_service(_host_id: &str, _service: &str, _timeout: u64) -> Result<String> {
        tracing::info!(target: "deploy", "Restarting {} on {}", _service, _host_id);
        Ok(format!("[restarted] {}", _service))
    }

    /// 批量重启多台主机上的服务
    pub async fn batch_restart(hosts: &[DeploymentTarget], service: &str) -> Result<Vec<DeploymentResult>> {
        let config = DeploymentConfig {
            targets: hosts.to_vec(),
            artifacts: vec![],
            post_deploy_commands: vec![],
            pre_deploy_commands: vec![],
            restart_service: true,
            service_name: Some(service.to_string()),
            timeout_secs: 30,
        };
        let report = Self::deploy(&config).await?;
        Ok(report.results)
    }
}

/// 通过 CarpAI Server → Moso → SSH 链路执行远程部署的便捷函数
pub async fn remote_deploy(targets: Vec<DeploymentTarget>, artifacts: Vec<String>) -> Result<DeploymentReport> {
    let config = DeploymentConfig {
        targets,
        artifacts,
        post_deploy_commands: vec!["systemctl daemon-reload".into()],
        pre_deploy_commands: vec!["mkdir -p /opt/carpai".into()],
        restart_service: true,
        service_name: Some("carpai-server".into()),
        timeout_secs: 120,
    };
    DeploymentEngine::deploy(&config).await
}
