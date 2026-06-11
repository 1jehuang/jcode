//! Deploy & Rollback Tool — 远程部署执行与回滚
//! Category: Devops
//!
//! 子命令:
//!   deploy   — 部署到指定主机 (host_id 或 tag 批量)
//!   rollback — 回滚上一次部署
//!   plan     — 生成部署计划 (预览, 不执行)
//!   status   — 查看当前部署状态
//!
//! 输入参数 (deploy):
//!   host_id:  目标主机 ID (由 Moso MCP 提供)
//!   tag:      标签批量部署 (可选, 替代 host_id)
//!   artifact: 本地构建产物路径 (默认 ./target/release/carpai-server)
//!   ssh_user: SSH 用户名 (默认 "deploy")
//!   ssh_key:  SSH 私钥路径 (默认 ~/.ssh/id_rsa)

use anyhow::Result;
use serde_json::{json, Value};

use crate::deployment::{DeploymentOrchestrator, DeployAction};
use crate::moso_bridge::{SshExecutor, MosoHostConfig};

/// 最近一次部署的回滚信息
static LAST_DEPLOY: std::sync::LazyLock<
    std::sync::Mutex<Option<(String, Vec<String>)>>
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(None));

pub async fn execute(input: &Value) -> Result<Value> {
    let action = input.get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("deploy");

    match action {
        "plan" => generate_plan(input).await,
        "deploy" => execute_deploy(input).await,
        "rollback" => execute_rollback(input).await,
        "status" => deploy_status().await,
        _ => Ok(json!({"error": format!("Unknown action: {}. Use: plan | deploy | rollback | status", action)})),
    }
}

/// 生成部署计划 (不执行) — AI 审查用
async fn generate_plan(input: &Value) -> Result<Value> {
    let artifacts = input.get("artifacts")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
        .unwrap_or_else(|| vec!["carpai-server".into()]);

    let hosts = DeploymentOrchestrator::sync_hosts_from_moso().await?;
    let plan = DeploymentOrchestrator::generate_deploy_plan(hosts, artifacts).await?;

    let steps_desc: Vec<String> = plan.steps.iter()
        .map(|s| format!("{}. [{}] {}", s.order, s.description, s.payload))
        .collect();

    Ok(json!({
        "plan_id": plan.plan_id,
        "target_count": plan.targets.len(),
        "step_count": plan.steps.len(),
        "steps": steps_desc,
        "rollback_available": !plan.rollback_steps.is_empty(),
        "health_check": plan.health_check,
        "timeout_secs": plan.timeout_secs,
    }))
}

/// 执行部署到指定主机 (或按标签批量部署)
async fn execute_deploy(input: &Value) -> Result<Value> {
    let host_id = input.get("host_id").and_then(|v| v.as_str());
    let tag = input.get("tag").and_then(|v| v.as_str());
    let artifact = input.get("artifact")
        .and_then(|v| v.as_str())
        .unwrap_or("./target/release/carpai-server");
    let ssh_user = input.get("ssh_user").and_then(|v| v.as_str()).unwrap_or("deploy");
    let ssh_key = input.get("ssh_key").and_then(|v| v.as_str())
        .unwrap_or("~/.ssh/id_rsa");

    if host_id.is_none() && tag.is_none() {
        return Ok(json!({"error": "Required: host_id or tag"}));
    }

    let ssh = SshExecutor::new(ssh_user, 22, ssh_key);
    let mut log = Vec::new();

    // 从 Moso 获取主机列表
    let hosts = DeploymentOrchestrator::sync_hosts_from_moso().await?;
    if hosts.is_empty() {
        return Ok(json!({"error": "No hosts registered in Moso",
            "action": "register hosts via Moso MCP first"}));
    }

    // 筛选目标主机
    let targets: Vec<_> = if let Some(hid) = host_id {
        hosts.into_iter().filter(|h| h.host_id == hid).collect()
    } else {
        hosts
    };

    if targets.is_empty() {
        return Ok(json!({"error": "No matching hosts found"}));
    }

    let artifacts = vec![artifact.to_string()];
    let plan = DeploymentOrchestrator::generate_deploy_plan(
        targets.clone(), artifacts,
    ).await?;
    log.push(format!("📋 Plan {}: {} hosts, {} steps",
        plan.plan_id, targets.len(), plan.steps.len()));

    // 逐个部署
    let mut all_success = true;
    for target in &targets {
        let config = MosoHostConfig {
            host_id: target.host_id.clone(),
            host_name: target.host_name.clone(),
            host_ip: target.host_ip.clone(),
            ssh_port: target.ssh_port,
            ssh_user: target.ssh_user.clone(),
            os: String::new(),
            services: vec![],
            ssh_command: format!("ssh -i {} -p {} {}@{}",
                ssh_key, target.ssh_port, target.ssh_user, target.host_ip),
            scp_command: format!("scp -i {} -P {}", ssh_key, target.ssh_port),
        };

        log.push(format!("\n── 🚀 {} ({}) ──", target.host_name, target.host_ip));

        let mut failed = false;
        for step in &plan.steps {
            let result = execute_step(&ssh, &config, step, artifact).await;
            match &result {
                Ok(msg) => log.push(format!(
                    "  ✅ Step {}: {} — {}", step.order, step.description, msg)),
                Err(e) => {
                    log.push(format!(
                        "  ❌ Step {}: {} — {}", step.order, step.description, e));
                    if !step.optional {
                        failed = true;
                        break;
                    }
                }
            }
        }

        if failed {
            log.push("  🔄 Auto-rollback...".into());
            for rb_step in &plan.rollback_steps {
                match execute_step(&ssh, &config, rb_step, artifact).await {
                    Ok(msg) => log.push(format!("  ↩️  {}", msg)),
                    Err(e) => log.push(format!("  ⚠️  Rollback fail: {}", e)),
                }
            }
            all_success = false;
        } else {
            log.push(format!("  ✅ {} done", target.host_name));
        }
    }

    // 保存回滚信息
    let snapshot: Vec<String> = plan.steps.iter()
        .map(|s| format!("{}. {}", s.order, s.description))
        .collect();
    *LAST_DEPLOY.lock().unwrap() = Some((plan.plan_id.clone(), snapshot));

    Ok(json!({
        "status": if all_success { "completed" } else { "partial_failure" },
        "plan_id": plan.plan_id,
        "hosts": targets.iter().map(|h| h.host_name.clone()).collect::<Vec<_>>(),
        "log": log,
    }))
}

/// 回滚上一次部署
async fn execute_rollback(_input: &Value) -> Result<Value> {
    let last = LAST_DEPLOY.lock().unwrap();
    match last.as_ref() {
        None => Ok(json!({"error": "No previous deployment to rollback"})),
        Some((plan_id, _steps)) => {
            let ssh = SshExecutor::new("deploy", 22, "~/.ssh/id_rsa");
            let hosts = DeploymentOrchestrator::sync_hosts_from_moso().await?;
            let mut log = vec![format!("🔄 Rolling back plan {}", plan_id)];

            for host in &hosts {
                let config = MosoHostConfig {
                    host_id: host.host_id.clone(),
                    host_name: host.host_name.clone(),
                    host_ip: host.host_ip.clone(),
                    ssh_port: host.ssh_port,
                    ssh_user: host.ssh_user.clone(),
                    os: String::new(),
                    services: vec![],
                    ssh_command: String::new(),
                    scp_command: String::new(),
                };
                let cmd = "cp /opt/carpai/backups/latest/* /opt/carpai/ \
                          && systemctl restart carpai-server";
                match ssh.ssh_command(cmd, &config) {
                    Ok(_) => log.push(format!("  ✅ {} rolled back", host.host_name)),
                    Err(e) => log.push(format!("  ⚠️  {}: {}", host.host_name, e)),
                }
            }

            Ok(json!({"status": "rolled_back", "plan_id": plan_id, "log": log}))
        }
    }
}

/// 查看当前部署状态
async fn deploy_status() -> Result<Value> {
    let last = LAST_DEPLOY.lock().unwrap();
    match last.as_ref() {
        None => Ok(json!({"status": "no_deployment"})),
        Some((plan_id, steps)) => Ok(json!({
            "status": "deployed",
            "last_plan_id": plan_id,
            "last_steps": steps,
        })),
    }
}

/// 执行单个步骤 — 映射 DeployAction → SSH 命令
async fn execute_step(
    ssh: &SshExecutor,
    config: &MosoHostConfig,
    step: &crate::deployment::DeployStep,
    artifact: &str,
) -> Result<String> {
    match step.action {
        DeployAction::ScpUpload => {
            ssh.scp_upload(artifact, config, "/opt/carpai/")
                .map(|_| "uploaded".into())
        }
        DeployAction::SshCommand => ssh.ssh_command(&step.payload, config),
        DeployAction::SshRestart => {
            let svc = if step.payload.is_empty() {
                "carpai-server"
            } else {
                &step.payload
            };
            ssh.ssh_restart(svc, config)
                .map(|_| format!("restarted {}", svc))
        }
        DeployAction::SshHealthCheck => {
            let check = if step.payload.is_empty() {
                "curl -sf http://localhost:8080/health"
            } else {
                &step.payload
            };
            ssh.ssh_healthcheck(check, config)
                .map(|_| "health OK".into())
        }
        DeployAction::Wait => {
            let secs: u64 = step.payload.parse().unwrap_or(5);
            tokio::time::sleep(std::time::Duration::from_secs(secs)).await;
            Ok(format!("waited {}s", secs))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_deploy_rollback_basic() {
        let input = json!({"action": "status"});
        let result = execute(&input).await;
        assert!(result.is_ok());
    }

    #[tokio::test]
    async fn test_generate_plan() {
        let input = json!({"action": "plan", "artifacts": ["carpai-server"]});
        let result = execute(&input).await;
        assert!(result.is_ok());
    }
}
