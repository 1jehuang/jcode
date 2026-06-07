//! 管理后台 API — 系统管理、用户管理、配额管理端点
//!
//! P3 计划: 对接 crates/carpai-server/src/enterprise/admin_api/

use axum::{
    extract::State,
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::RwLock;

/// 管理 API 共享状态
#[derive(Clone)]
pub struct AdminState {
    pub users: Arc<RwLock<Vec<AdminUser>>>,
    pub orgs: Arc<RwLock<Vec<Organization>>>,
    pub started_at: chrono::DateTime<chrono::Utc>,
}

impl AdminState {
    pub fn new() -> Self {
        Self {
            users: Arc::new(RwLock::new(Vec::new())),
            orgs: Arc::new(RwLock::new(Vec::new())),
            started_at: chrono::Utc::now(),
        }
    }
}

// ── 数据模型 ──

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminUser {
    pub id: String,
    pub name: String,
    pub email: String,
    pub role: UserRole,
    pub org_id: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UserRole {
    Admin,
    Member,
    Viewer,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Organization {
    pub id: String,
    pub name: String,
    pub plan: String,
    pub users_count: u32,
}

// ── API 端点 ──

/// GET /admin/users — 列出所有用户
pub async fn list_users(State(state): State<AdminState>) -> Json<Vec<AdminUser>> {
    let users = state.users.read().await;
    Json(users.clone())
}

/// GET /admin/orgs — 列出所有组织
pub async fn list_orgs(State(state): State<AdminState>) -> Json<Vec<Organization>> {
    let orgs = state.orgs.read().await;
    Json(orgs.clone())
}

/// GET /admin/health — 系统健康状态
pub async fn admin_health(State(state): State<AdminState>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "status": "healthy",
        "uptime_seconds": (chrono::Utc::now() - state.started_at).num_seconds(),
        "users": state.users.read().await.len(),
        "orgs": state.orgs.read().await.len(),
    }))
}

/// 构建管理 API 路由
pub fn admin_routes(state: AdminState) -> axum::Router {
    axum::Router::new()
        .route("/admin/users", axum::routing::get(list_users))
        .route("/admin/orgs", axum::routing::get(list_orgs))
        .route("/admin/health", axum::routing::get(admin_health))
        .with_state(state)
}
