//! 企业审计日志 — 操作记录、合规追踪、安全事件
//!
//! P3 计划: 对接 crates/carpai-server/src/enterprise/audit/mod.rs

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::RwLock;

/// 审计日志条目
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry {
    pub id: String,
    pub timestamp: DateTime<Utc>,
    pub actor: String,
    pub action: AuditAction,
    pub resource: String,
    pub result: AuditResult,
    pub ip_address: Option<String>,
    pub details: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditAction {
    UserLogin,
    UserLogout,
    ApiKeyCreated,
    ApiKeyRevoked,
    OrgCreated,
    OrgDeleted,
    QuotaChanged,
    ModelAccessed,
    ConfigModified,
    PermissionGranted,
    PermissionRevoked,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditResult {
    Success,
    Denied,
    Error(String),
}

/// 审计日志管理器
pub struct AuditManager {
    entries: Arc<RwLock<Vec<AuditEntry>>>,
    max_entries: usize,
}

impl AuditManager {
    pub fn new(max_entries: usize) -> Self {
        Self {
            entries: Arc::new(RwLock::new(Vec::new())),
            max_entries,
        }
    }

    /// 记录审计事件
    pub async fn record(&self, action: AuditAction, actor: &str, resource: &str, result: AuditResult) {
        let entry = AuditEntry {
            id: uuid::Uuid::new_v4().to_string(),
            timestamp: Utc::now(),
            actor: actor.to_string(),
            action,
            resource: resource.to_string(),
            result,
            ip_address: None,
            details: None,
        };

        let mut entries = self.entries.write().await;
        entries.push(entry);
        if entries.len() > self.max_entries {
            entries.remove(0);
        }
    }

    /// 查询审计日志（最近 N 条）
    pub async fn query(&self, limit: usize) -> Vec<AuditEntry> {
        let entries = self.entries.read().await;
        let start = entries.len().saturating_sub(limit);
        entries[start..].to_vec()
    }

    /// 按操作类型过滤
    pub async fn filter_by_action(&self, action: &AuditAction) -> Vec<AuditEntry> {
        let entries = self.entries.read().await;
        entries.iter()
            .filter(|e| std::mem::discriminant(&e.action) == std::mem::discriminant(action))
            .cloned()
            .collect()
    }
}
