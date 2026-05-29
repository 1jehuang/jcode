//! Enterprise features (Multi-tenant + Quota + Audit)
//!
//! This module provides enterprise-grade functionality for CarpAI Server:
//! - Multi-tenancy with tenant context extraction
//! - Usage quota tracking and enforcement
//! - Audit logging for compliance

pub mod multi_tenant;
pub mod quota;
pub mod audit;

pub use multi_tenant::{TenantContext, TenantExtractor};
pub use quota::{UsageQuota, QuotaTracker, QuotaEnforcer};
<<<<<<< Updated upstream
pub use audit::{AuditEvent, AuditWriter};
=======
pub use audit::{AuditLog, AuditEvent, AuditWriter};
>>>>>>> Stashed changes
