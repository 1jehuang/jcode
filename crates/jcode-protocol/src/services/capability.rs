//! Purpose: Describe capability availability with truthful unsupported and offline states.
//! Invariants: Supported is authoritative only with a source; unavailable reasons never imply a fallback.
//! Outbound module/file tree:
//! crates/jcode-protocol/src/services/capability.rs
//! ├── crates/jcode-protocol/src/services/connection.rs
//! └── external: serde [runtime]
//! Inbound consuming file tree:
//! crates/jcode-protocol/src/services/capability.rs
//! ├── crates/jcode-protocol/src/services/mod.rs
//! └── crates/jcode-protocol/src/services/tests.rs

use super::connection::ConnectionRef;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ServiceOperation {
    Connect,
    Disconnect,
    Refresh,
    Revoke,
    Attach,
    Move,
    Fork,
    ReadStatus,
    Publish,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AvailabilityReason {
    UnsupportedByProvider,
    NoDocumentedApi,
    MissingService,
    MissingEntitlement,
    MissingClientCapability,
    RequiresUserConsent,
    OfflineUnknown,
    PolicyDenied,
    Retired,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ServiceCapability {
    pub provider_id: Option<String>,
    pub account_id: Option<String>,
    pub operation: ServiceOperation,
    pub host_id: String,
    pub client_id: String,
    pub supported: bool,
    pub reason: Option<AvailabilityReason>,
    pub source: String,
    pub source_version: String,
    pub observed_at_unix_ms: u64,
    pub expires_at_unix_ms: Option<u64>,
    pub requires_consent: bool,
    pub has_billing_effect: bool,
    pub connection: Option<ConnectionRef>,
}

impl ServiceCapability {
    pub fn validate(&self, now_unix_ms: u64) -> Result<(), &'static str> {
        if self.source.is_empty()
            || self.source_version.is_empty()
            || self.host_id.is_empty()
            || self.client_id.is_empty()
        {
            return Err("capability source and placement are required");
        }
        if self.supported != self.reason.is_none() {
            return Err("supported capability must have no unavailable reason");
        }
        if self
            .expires_at_unix_ms
            .is_some_and(|expiry| expiry <= self.observed_at_unix_ms)
        {
            return Err("capability expiry must follow observation");
        }
        if self
            .expires_at_unix_ms
            .is_some_and(|expiry| expiry <= now_unix_ms)
            && self.supported
        {
            return Err("expired capability cannot be supported");
        }
        if let Some(connection) = &self.connection {
            connection.validate()?;
        }
        Ok(())
    }
}
