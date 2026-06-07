//! Enterprise Features Module
//!
//! 企业级功能桥接模块 — 实现在 crates/carpai-server/src/enterprise/
//! Gate: `#[cfg(feature = "enterprise")]`

pub mod admin_api;
pub mod audit;
pub mod auth;
pub mod database;
pub mod discovery;
pub mod distributed;
pub mod inference;
pub mod metrics;
pub mod node;
pub mod rate_limiter;
pub mod scheduler;
pub mod usage;
pub mod vm_inference;
