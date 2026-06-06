//! 审计日志（轻量兼容桩 — CLI 模式）
//!
//! 完整审计实现: crates/carpai-security/src/audit_chain.rs
//!   - SHA-256 链式密封审计链
//!   - 不可篡改的审计条目
//!   - 等保三级要求: 180天审计日志留存
//!
//! Enterprise 模式通过 `server-enterprise` feature 启用。

/// CLI 模式下的审计桩（企业版使用 carpai-security::audit_chain::AuditChain）
pub fn placeholder() -> &'static str { "audit_log (enterprise mode loads carpai-security::audit_chain)" }

