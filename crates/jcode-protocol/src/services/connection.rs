//! Purpose: Describe connection identity and lifecycle without storing credential values.
//! Invariants: Opaque references confer no authority and are never resolved by this module.
//! Outbound module/file tree:
//! crates/jcode-protocol/src/services/connection.rs
//! ├── external: serde [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-protocol/src/services/connection.rs
//! ├── crates/jcode-protocol/src/services/capability.rs
//! ├── crates/jcode-protocol/src/services/mod.rs
//! └── crates/jcode-protocol/src/services/tests.rs

use serde::{Deserialize, Serialize};

/// A lookup handle owned by the existing secret store, never a token or credential value.
/// Adapters must reauthenticate and authorize any lookup. Do not place in launch URLs.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct OpaqueSecretRef(String);

impl OpaqueSecretRef {
    pub fn new(handle: String) -> Result<Self, &'static str> {
        if handle.is_empty() || handle.len() > 256 || handle.chars().any(char::is_control) {
            return Err("invalid opaque secret reference");
        }
        Ok(Self(handle))
    }
}

impl std::fmt::Debug for OpaqueSecretRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OpaqueSecretRef([redacted])")
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionLifecycle {
    Disconnected,
    Authorizing,
    AwaitingUser,
    Connected,
    Refreshing,
    Degraded,
    Revoking,
    Revoked,
}

/// Endpoint and account are separate cache/authorization scopes. Host is execution placement,
/// device is the initiating client. A session-scoped connection must name its session.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ConnectionRef {
    pub connection_id: String,
    pub provider_id: String,
    pub endpoint: String,
    pub account_id: String,
    pub host_id: String,
    pub device_id: Option<String>,
    pub session_id: Option<String>,
    pub revision: u64,
    pub revocation_epoch: u64,
}

impl ConnectionRef {
    pub fn validate(&self) -> Result<(), &'static str> {
        for value in [
            &self.connection_id,
            &self.provider_id,
            &self.endpoint,
            &self.account_id,
            &self.host_id,
        ] {
            if value.is_empty() || value.len() > 2048 || value.chars().any(char::is_control) {
                return Err("invalid connection identity");
            }
        }
        if self
            .device_id
            .iter()
            .chain(self.session_id.iter())
            .any(|v| v.is_empty() || v.len() > 256 || v.chars().any(char::is_control))
        {
            return Err("invalid connection scope");
        }
        Ok(())
    }
}
