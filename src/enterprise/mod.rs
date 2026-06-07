//! Enterprise Features Module
//!
//! This module provides enterprise bridging types that delegate to
//! `crates/carpai-server/src/enterprise/` for full implementations.
//! Gate: `#[cfg(feature = "enterprise")]`

// 核心桥接模块 — 实现在 crates/carpai-server/src/enterprise/
pub mod database;
pub mod discovery;
pub mod distributed;
pub mod inference;
pub mod metrics;
pub mod node;
pub mod rate_limiter;
pub mod scheduler;
pub mod vm_inference;
