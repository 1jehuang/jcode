//! 企业认证授权 — JWT、RBAC、API Key 管理
//!
//! P3 计划: 对接 crates/carpai-server/src/enterprise/auth.rs

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

/// 企业用户
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnterpriseUser {
    pub id: String,
    pub name: String,
    pub email: String,
    pub org_id: String,
    pub role: UserRole,
    pub api_keys: Vec<ApiKeyInfo>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum UserRole {
    Owner,
    Admin,
    Member,
    Viewer,
}

/// API Key 信息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiKeyInfo {
    pub id: String,
    pub name: String,
    pub prefix: String, // 前 8 字符用于识别
    pub created_at: String,
    pub last_used: Option<String>,
    pub revoked: bool,
}

/// 企业用户存储
pub struct EnterpriseAuthStore {
    users: Arc<RwLock<HashMap<String, EnterpriseUser>>>,
    api_keys: Arc<RwLock<HashMap<String, String>>>, // key_hash → user_id
}

impl EnterpriseAuthStore {
    pub fn new() -> Self {
        Self {
            users: Arc::new(RwLock::new(HashMap::new())),
            api_keys: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// 添加用户
    pub async fn add_user(&self, user: EnterpriseUser) {
        self.users.write().await.insert(user.id.clone(), user);
    }

    /// 通过 API Key 查找用户
    pub async fn find_by_api_key(&self, key_hash: &str) -> Option<EnterpriseUser> {
        let keys = self.api_keys.read().await;
        let user_id = keys.get(key_hash)?;
        self.users.read().await.get(user_id).cloned()
    }

    /// 注册 API Key
    pub async fn register_api_key(&self, user_id: &str, key_hash: &str, key_name: &str, prefix: &str) {
        self.api_keys.write().await.insert(key_hash.to_string(), user_id.to_string());
        if let Some(user) = self.users.write().await.get_mut(user_id) {
            user.api_keys.push(ApiKeyInfo {
                id: uuid::Uuid::new_v4().to_string(),
                name: key_name.to_string(),
                prefix: prefix.to_string(),
                created_at: chrono::Utc::now().to_rfc3339(),
                last_used: None,
                revoked: false,
            });
        }
    }

    /// 撤销 API Key
    pub async fn revoke_api_key(&self, user_id: &str, key_id: &str) -> bool {
        if let Some(user) = self.users.write().await.get_mut(user_id) {
            if let Some(key) = user.api_keys.iter_mut().find(|k| k.id == key_id) {
                key.revoked = true;
                return true;
            }
        }
        false
    }
}
