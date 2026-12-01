//! Purpose: Expose path-explicit transactional workflow storage with scoped records, bounded payloads and opaque claim fences.
//! Invariants: The store performs no execution or network effects; trusted callers supply scope and clock, and pending cancellation is distinct from confirmed teardown.
//! Outbound module/file tree:
//! crates/jcode-workflow-store/src/lib.rs
//! ├── crates/jcode-workflow-store/src/effects.rs
//! ├── crates/jcode-workflow-store/src/recovery_tests.rs
//! ├── crates/jcode-workflow-store/src/repository.rs
//! ├── crates/jcode-workflow-store/src/runtime.rs
//! ├── crates/jcode-workflow-store/src/runtime_tests.rs
//! ├── crates/jcode-workflow-store/src/tests.rs
//! ├── crates/jcode-workflow-types/src/lib.rs
//! ├── external: anyhow [runtime]
//! ├── external: chrono [runtime]
//! ├── external: serde [runtime]
//! └── external: serde_json [runtime]
//! Inbound consuming file tree:
//! crates/jcode-workflow-store/src/lib.rs
//! ├── crates/jcode-app-core/src/ambient/workflow_mirror.rs
//! ├── crates/jcode-app-core/src/ambient/workflow_mirror_tests.rs
//! ├── crates/jcode-workflow-store/src/effects.rs
//! ├── crates/jcode-workflow-store/src/recovery_tests.rs
//! ├── crates/jcode-workflow-store/src/repository.rs
//! ├── crates/jcode-workflow-store/src/runtime.rs
//! ├── crates/jcode-workflow-store/src/runtime_tests.rs
//! └── crates/jcode-workflow-store/src/tests.rs

mod effects;
#[cfg(test)]
mod recovery_tests;
mod repository;
mod runtime;
#[cfg(test)]
mod runtime_tests;
#[cfg(test)]
mod tests;

pub use effects::{EffectEntry, EffectStatus};
pub use jcode_workflow_types as types;
pub use repository::WorkflowStore;
pub use runtime::Worker;

use anyhow::{Result, ensure};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use types::{WORKFLOW_SCHEMA_VERSION, WorkflowRecord};

pub const MAX_JSON_BYTES: usize = 64 * 1024;
pub const MAX_PAGE: usize = 256;
pub const MAX_LEASE_SECONDS: i64 = 3600;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    tenant: String,
    owner: String,
}
impl Scope {
    pub fn new(tenant: impl Into<String>, owner: impl Into<String>) -> Result<Self> {
        let scope = Self {
            tenant: tenant.into(),
            owner: owner.into(),
        };
        identifier(&scope.tenant)?;
        identifier(&scope.owner)?;
        Ok(scope)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub record: WorkflowRecord,
    /// Storage CAS version, independent of execution attempt generation.
    pub revision: u64,
}

/// Opaque bearer fence. A lease is not an external effect authorization grant.
#[derive(Debug, Clone)]
pub struct Claim {
    workflow: String,
    token: String,
    generation: u64,
}

#[derive(Debug, Clone, Copy)]
pub enum Completion {
    Completed,
    Failed,
}

fn identifier(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control),
        "invalid identifier"
    );
    Ok(())
}
fn encode<T: Serialize>(value: &T) -> Result<String> {
    let json = serde_json::to_string(value)?;
    ensure!(json.len() <= MAX_JSON_BYTES, "record exceeds storage limit");
    Ok(json)
}
fn decode<T: serde::de::DeserializeOwned>(json: &str) -> Result<T> {
    ensure!(json.len() <= MAX_JSON_BYTES, "stored record exceeds limit");
    Ok(serde_json::from_str(json)?)
}
fn validate(record: &WorkflowRecord) -> Result<()> {
    ensure!(
        record.schema_version == WORKFLOW_SCHEMA_VERSION,
        "unsupported record schema"
    );
    identifier(&record.workflow_id.0)?;
    identifier(&record.attempt_id.0)?;
    identifier(&record.input_digest)?;
    if let Some(policy) = &record.trigger.recurrence {
        policy.validate().map_err(anyhow::Error::msg)?;
    }
    Ok(())
}
fn lease_until(now: DateTime<Utc>, seconds: i64) -> Result<i64> {
    ensure!(
        (1..=MAX_LEASE_SECONDS).contains(&seconds),
        "invalid lease duration"
    );
    now.timestamp_millis()
        .checked_add(seconds * 1000)
        .ok_or_else(|| anyhow::anyhow!("time overflow"))
}
