//! Enterprise Features Module
//!
//! This module contains enterprise-grade features: multi-tenant, RBAC,
//! distributed inference, audit logging, usage tracking, etc.
//! Enterprise server code was migrated here from `crates/carpai-enterprise-server/`.
//!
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
