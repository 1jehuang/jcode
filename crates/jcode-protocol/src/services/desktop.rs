//! Purpose: Separate Desktop process launch acknowledgement from daemon and session attachment.
//! Invariants: Accepted launch does not claim connection or session attachment; each state is explicit.
//! Outbound module/file tree:
//! crates/jcode-protocol/src/services/desktop.rs
//! └── external: serde [runtime]
//! Inbound consuming file tree:
//! crates/jcode-protocol/src/services/desktop.rs
//! ├── crates/jcode-protocol/src/services/mod.rs
//! └── crates/jcode-protocol/src/services/tests.rs

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DesktopLaunchRequest {
    pub request_id: String,
    pub host_id: String,
    pub client_version: String,
    pub transport_id: String,
    pub continuation_ticket_id: Option<String>,
}

impl DesktopLaunchRequest {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.request_id.is_empty()
            || self.host_id.is_empty()
            || self.client_version.is_empty()
            || self.transport_id.is_empty()
        {
            return Err("desktop launch identity is incomplete");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DesktopAttachment {
    NotObserved,
    DaemonConnected,
    SessionAttached,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DesktopLaunchAck {
    pub request_id: String,
    pub process_launch_accepted: bool,
    pub attachment: DesktopAttachment,
    pub daemon_id: Option<String>,
    pub session_id: Option<String>,
    pub receipt_id: String,
    pub error: Option<String>,
}

impl DesktopLaunchAck {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.request_id.is_empty() || self.receipt_id.is_empty() {
            return Err("desktop acknowledgement identity is incomplete");
        }
        if matches!(self.attachment, DesktopAttachment::SessionAttached)
            && (self.daemon_id.is_none() || self.session_id.is_none())
        {
            return Err("session attachment requires daemon and session identities");
        }
        if self.process_launch_accepted && self.error.is_some() {
            return Err("accepted launch cannot carry an error");
        }
        Ok(())
    }
}
