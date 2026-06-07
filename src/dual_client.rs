//! CarpAI 双客户端集成代码 — deepseek-carp + dscarp-lapce 共享层
//!
//! 两个客户端:
//!   - deepseek-carp:  AI IDE, 连接 prod 环境, 通过 gRPC 调 CarpAI Server
//!   - dscarp-lapce:   代码编辑器, 连接 staging 环境, 通过 gRPC 调 CarpAI Server
//!
//! 两者共享:
//!   - CarpAI Server (AI 规划 + Moso 主机元数据)
//!   - SshExecutor (各自用本地 SSH key)
//!   - Moso MCP 工具 (只读主机信息)
//!
//! 两者独立:
//!   - SSH key 文件
//!   - 目标主机列表
//!   - 部署范围 (deepseek→prod, lapce→staging)

use crate::moso_bridge::{MosoDeployTemplate, MosoHostConfig, SshExecutor, McpCaller};
use anyhow::Result;
use serde::{Deserialize, Serialize};

/// 客户端身份标识
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ClientIdentity {
    DeepSeekCarp { version: String },
    DscarpLapce { version: String },
}

impl ClientIdentity {
    pub fn name(&self) -> &str {
        match self {
            Self::DeepSeekCarp { .. } => "deepseek-carp",
            Self::DscarpLapce { .. } => "dscarp-lapce",
        }
    }

    /// 各自负责的部署目标标签
    pub fn default_tags(&self) -> Vec<&str> {
        match self {
            Self::DeepSeekCarp { .. } => vec!["production", "gpu"],
            Self::DscarpLapce { .. } => vec!["staging", "cpu", "dev"],
        }
    }
}

/// 客户端配置
#[derive(Debug, Clone)]
pub struct ClientConfig {
    pub identity: ClientIdentity,
    pub ssh_user: String,
    pub ssh_key_path: String,
    pub carpai_server_addr: String, // gRPC 地址
}

/// 双客户端管理器 — 统一 deepseek-carp 和 dscarp-lapce 的部署入口
pub struct DualClientManager {
    pub config: ClientConfig,
    pub ssh: SshExecutor,
}

impl DualClientManager {
    pub fn new(config: ClientConfig) -> Self {
        let ssh = SshExecutor::new(
            &config.ssh_user,
            22,
            &config.ssh_key_path,
        );
        Self { config, ssh }
    }

    /// 一键部署 — 按客户端身份选择目标环境
    ///
    /// deepseek-carp: 搜索 "production" 标签 → 部署到 prod 机器
    /// dscarp-lapce:  搜索 "staging" 标签 → 部署到 staging 机器
    pub async fn deploy(&self, mcp: &dyn McpCaller, artifact_path: &str) -> Result<Vec<String>> {
        let tags = self.config.identity.default_tags();
        let mut all_logs = Vec::new();

        all_logs.push(format!("🔷 {} deploying...", self.config.identity.name()));

        for tag in &tags {
            match crate::moso_bridge::deploy_by_tag(mcp, tag, artifact_path, &self.ssh).await {
                Ok(log) => all_logs.extend(log),
                Err(e) => all_logs.push(format!("  ⚠️ Tag '{}' failed: {}", tag, e)),
            }
        }

        all_logs.push(format!("✅ {} deployment complete", self.config.identity.name()));
        Ok(all_logs)
    }

    /// 单主机部署 — 指定具体主机
    pub async fn deploy_to_host(
        &self,
        mcp: &dyn McpCaller,
        host_id: &str,
        artifact_path: &str,
    ) -> Result<Vec<String>> {
        crate::moso_bridge::deploy_one_host(mcp, host_id, artifact_path, &self.ssh).await
    }
}

/// dscarp-lapce 专用: 默认客户端工厂
pub fn lapce_default() -> DualClientManager {
    DualClientManager::new(ClientConfig {
        identity: ClientIdentity::DscarpLapce {
            version: env!("CARGO_PKG_VERSION").into(),
        },
        ssh_user: "deploy".into(),
        ssh_key_path: "~/.ssh/id_rsa".into(),
        carpai_server_addr: "localhost:50051".into(),
    })
}

/// deepseek-carp 专用: 默认客户端工厂
pub fn deepseek_default() -> DualClientManager {
    DualClientManager::new(ClientConfig {
        identity: ClientIdentity::DeepSeekCarp {
            version: env!("CARGO_PKG_VERSION").into(),
        },
        ssh_user: "deploy".into(),
        ssh_key_path: "~/.ssh/deepseek_deploy".into(),
        carpai_server_addr: "carpai.internal:50051".into(),
    })
}
