//! Moso MCP → SSH 部署执行桥接 (dscarp-lapce 侧)
//!
//! Lapce IDE 调用链:
//!   1. MCP: edgeops_search_by_tag("gpu")    → 主机列表
//!   2. MCP: edgeops_get_host_config(id)     → SSH 配置
//!   3. MCP: edgeops_deploy_template(name)   → 部署步骤
//!   4. SSH: 本地执行 scp + ssh systemctl
//!
//! 此模块供 dscarp-lapce 集成使用, CarpAI Server 不直接调用。

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::process::Command;

// ═══ Moso MCP 返回类型 ══════════════════════════════════════

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MosoHost {
    pub host_id: String,
    pub host_name: String,
    pub host_ip: String,
    pub ssh_port: u16,
    pub group_path: String,
    pub tags: Vec<String>,
    pub os: String,
    pub services: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MosoHostConfig {
    pub host_id: String,
    pub host_name: String,
    pub host_ip: String,
    pub ssh_port: u16,
    pub ssh_user: String,
    pub os: String,
    pub services: Vec<String>,
    pub ssh_command: String,
    pub scp_command: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MosoDeployTemplate {
    pub name: String,
    pub description: String,
    pub steps: Vec<MosoDeployStep>,
    pub rollback: Vec<MosoDeployStep>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MosoDeployStep {
    pub order: u32,
    pub action: String, // scp_upload / ssh_command / ssh_restart / ssh_healthcheck
    pub payload: String,
    pub description: String,
}

// ═══ SSH 执行引擎 (Lapce 本地) ═════════════════════════════

pub struct SshExecutor {
    default_user: String,
    default_port: u16,
    ssh_key_path: String,
}

impl SshExecutor {
    pub fn new(user: &str, port: u16, key_path: &str) -> Self {
        Self {
            default_user: user.into(),
            default_port: port,
            ssh_key_path: key_path.into(),
        }
    }

    /// 执行 scp 上传
    pub fn scp_upload(&self, local_path: &str, config: &MosoHostConfig, remote_path: &str) -> Result<String> {
        let cmd = format!(
            "scp -i {} -P {} -r {} {}@{}:{}",
            self.ssh_key_path, config.ssh_port, local_path,
            config.ssh_user, config.host_ip, remote_path
        );
        self.run_cmd(&cmd)
    }

    /// 执行 ssh 命令
    pub fn ssh_command(&self, command: &str, config: &MosoHostConfig) -> Result<String> {
        let cmd = format!(
            "ssh -i {} -p {} {}@{} '{}'",
            self.ssh_key_path, config.ssh_port, config.ssh_user, config.host_ip, command
        );
        self.run_cmd(&cmd)
    }

    /// 重启服务
    pub fn ssh_restart(&self, service: &str, config: &MosoHostConfig) -> Result<String> {
        self.ssh_command(&format!("systemctl restart {}", service), config)
    }

    /// 健康检查
    pub fn ssh_healthcheck(&self, url: &str, config: &MosoHostConfig) -> Result<String> {
        self.ssh_command(&format!("curl -sf {}", url), config)
    }

    fn run_cmd(&self, cmd: &str) -> Result<String> {
        tracing::info!(target: "moso-bridge", "Exec: {}", cmd);
        let output = if cfg!(target_os = "windows") {
            Command::new("cmd").args(["/C", cmd]).output()
        } else {
            Command::new("sh").args(["-c", cmd]).output()
        }?;
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        if !output.status.success() {
            anyhow::bail!("SSH failed: {}", stderr);
        }
        Ok(stdout)
    }
}

// ═══ 一键部署流程 ══════════════════════════════════════════

/// 完整部署流程 — Lapce 一键调用
///
/// ```ignore
/// // 在 dscarp-lapce 中:
/// let result = moso_bridge::deploy_one_host(
///     &mcp_client,        // MCP Client 连接 CarpAI
///     "prod-1",           // 目标主机 ID
///     "./target/release/carpai-server", // 本地构建产物
///     &ssh_executor,      // SSH 执行器
/// ).await?;
/// ```
pub async fn deploy_one_host(
    _mcp: &dyn McpCaller,  // trait: 调用 CarpAI 内置 Moso MCP
    host_id: &str,
    artifact_path: &str,
    ssh: &SshExecutor,
) -> Result<Vec<String>> {
    let mut log = Vec::new();
    log.push(format!("🚀 Starting deployment to {}", host_id));

    // Step 1: 获取主机配置
    log.push("  → Getting host config...".into());
    let host_json = _mcp.call_tool("moso", "edgeops_get_host_config", serde_json::json!({"host_id": host_id})).await?;
    let config: MosoHostConfig = serde_json::from_str(&host_json)?;
    log.push(format!("     Host: {} ({}:{})", config.host_name, config.host_ip, config.ssh_port));

    // Step 2: 获取部署模板
    log.push("  → Getting deploy template...".into());
    let tmpl_json = _mcp.call_tool("moso", "edgeops_deploy_template", serde_json::json!({"template_name": "carpai-server"})).await?;
    let template: MosoDeployTemplate = serde_json::from_str(&tmpl_json)?;
    log.push(format!("     Template: {} ({} steps)", template.name, template.steps.len()));

    // Step 3: 执行部署步骤
    for step in &template.steps {
        log.push(format!("  → Step {}: {}", step.order, step.description));
        match step.action.as_str() {
            "scp_upload" => {
                ssh.scp_upload(artifact_path, &config, "/opt/carpai/")?;
                log.push("     ✅ Uploaded".into());
            }
            "ssh_command" => {
                let out = ssh.ssh_command(&step.payload, &config)?;
                log.push(format!("     ✅ {}", out.trim()));
            }
            "ssh_restart" => {
                let svc = if step.payload.is_empty() { "carpai-server" } else { &step.payload };
                ssh.ssh_restart(svc, &config)?;
                log.push(format!("     ✅ Restarted {}", svc));
            }
            "ssh_healthcheck" => {
                let check = if step.payload.is_empty() { "curl -sf http://localhost:8080/health" } else { &step.payload };
                ssh.ssh_healthcheck(check, &config)?;
                log.push("     ✅ Health OK".into());
            }
            other => log.push(format!("     ⚠️ Unknown action: {}", other)),
        }
    }

    log.push(format!("✅ Deployment to {} complete!", host_id));
    Ok(log)
}

/// 批量部署 — 按标签选择目标主机
pub async fn deploy_by_tag(
    mcp: &dyn McpCaller,
    tag: &str,
    artifact_path: &str,
    ssh: &SshExecutor,
) -> Result<Vec<String>> {
    let mut log = Vec::new();
    log.push(format!("🚀 Batch deploy by tag: {}", tag));

    // Step 1: 搜索主机
    let hosts_json = mcp.call_tool("moso", "edgeops_search_by_tag", serde_json::json!({"tag": tag})).await?;
    let hosts: Vec<MosoHost> = serde_json::from_str(&hosts_json)?;
    log.push(format!("  → Found {} hosts with tag '{}'", hosts.len(), tag));

    // Step 2: 逐个部署
    for host in &hosts {
        log.push(format!("\n── Deploying {} ({}) ──", host.host_name, host.host_ip));
        match deploy_one_host(mcp, &host.host_id, artifact_path, ssh).await {
            Ok(host_log) => log.extend(host_log),
            Err(e) => log.push(format!("  ❌ Failed: {}", e)),
        }
    }

    log.push(format!("\n✅ Batch deploy complete: {} hosts", hosts.len()));
    Ok(log)
}

// ═══ MCP 调用 trait ═══════════════════════════════════════

/// MCP 调用接口 — dscarp-lapce 实现此 trait 连接 CarpAI Server
#[async_trait::async_trait]
pub trait McpCaller: Send + Sync {
    async fn call_tool(&self, server: &str, tool: &str, args: serde_json::Value) -> Result<String>;
}
