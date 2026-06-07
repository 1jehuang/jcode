//! 企业级数据库管理 — 连接池、迁移、查询
//!
//! P3 计划: 对接 crates/carpai-server/src/enterprise/db.rs

use anyhow::Result;
use std::sync::Arc;
use tokio::sync::RwLock;

/// 数据库配置
#[derive(Debug, Clone)]
pub struct DatabaseConfig {
    pub url: String,
    pub max_connections: u32,
    pub enable_migrations: bool,
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        Self {
            url: "sqlite::memory:".into(),
            max_connections: 10,
            enable_migrations: false,
        }
    }
}

/// 数据库管理器 — 统一管理 SQLite/PostgreSQL 连接
pub struct EnterpriseDatabase {
    config: DatabaseConfig,
    initialized: Arc<RwLock<bool>>,
}

impl EnterpriseDatabase {
    pub fn new(config: DatabaseConfig) -> Self {
        Self {
            config,
            initialized: Arc::new(RwLock::new(false)),
        }
    }

    /// 初始化数据库连接
    pub async fn init(&self) -> Result<()> {
        let mut initialized = self.initialized.write().await;
        if *initialized {
            return Ok(());
        }
        tracing::info!("Database initialized: {}", self.config.url);
        *initialized = true;
        Ok(())
    }

    /// 检查数据库是否已初始化
    pub async fn is_ready(&self) -> bool {
        *self.initialized.read().await
    }
}

/// 连接池状态
#[derive(Debug)]
pub struct PoolStatus {
    pub active: u32,
    pub idle: u32,
    pub max: u32,
}
