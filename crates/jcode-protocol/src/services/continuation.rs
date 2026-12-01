//! Purpose: Bind remote continuation requests to audience, revision and one-time redemption state.
//! Invariants: Tickets are not bearer credentials, never contain secrets, and stale or expired epochs cannot execute.
//! Outbound module/file tree:
//! crates/jcode-protocol/src/services/continuation.rs
//! └── external: serde [runtime]
//! Inbound consuming file tree:
//! crates/jcode-protocol/src/services/continuation.rs
//! ├── crates/jcode-protocol/src/services/mod.rs
//! └── crates/jcode-protocol/src/services/tests.rs

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ContinuationKind {
    Attach,
    Move,
    Fork,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ContinuationTicket {
    pub ticket_id: String,
    pub kind: ContinuationKind,
    pub account_id: String,
    pub host_id: String,
    pub transport_id: String,
    pub source_session_id: String,
    pub target_session_id: Option<String>,
    pub expected_source_revision: u64,
    pub lease_epoch: u64,
    pub expires_at_unix_ms: u64,
    pub redeem_once: bool,
}

impl ContinuationTicket {
    /// Shape validation only. Atomic redemption and authenticated lookup belong to the adapter.
    pub fn validate(&self, now_unix_ms: u64) -> Result<(), &'static str> {
        if self.ticket_id.is_empty()
            || self.account_id.is_empty()
            || self.host_id.is_empty()
            || self.transport_id.is_empty()
            || self.source_session_id.is_empty()
        {
            return Err("continuation identity is incomplete");
        }
        if self.expires_at_unix_ms <= now_unix_ms || !self.redeem_once {
            return Err("continuation ticket is not redeem-once and live");
        }
        if matches!(self.kind, ContinuationKind::Move | ContinuationKind::Fork)
            && self.target_session_id.is_none()
        {
            return Err("move and fork require a target session");
        }
        Ok(())
    }

    /// Recheck caller/target binding immediately before an adapter's atomic redemption.
    pub fn validate_redemption(
        &self,
        now_unix_ms: u64,
        account_id: &str,
        host_id: &str,
        transport_id: &str,
        source_revision: u64,
        lease_epoch: u64,
    ) -> Result<(), &'static str> {
        self.validate(now_unix_ms)?;
        if self.account_id != account_id
            || self.host_id != host_id
            || self.transport_id != transport_id
            || self.expected_source_revision != source_revision
            || self.lease_epoch != lease_epoch
        {
            return Err("continuation redemption binding mismatch");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Omission {
    Credentials,
    Artifacts,
    ToolState,
    HiddenReasoning,
    Images,
    ProviderState,
    LocalFiles,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ContinuationResult {
    pub kind: ContinuationKind,
    pub accepted: bool,
    pub receipt_id: String,
    pub source_session_id: String,
    pub target_session_id: Option<String>,
    pub destination_revision: Option<u64>,
    pub omissions: Vec<Omission>,
    pub failure_reason: Option<String>,
}
