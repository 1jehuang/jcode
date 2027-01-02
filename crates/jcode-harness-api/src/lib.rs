//! Stable, versioned client API for the jcode harness (agent runtime).
//!
//! This crate defines the *public* boundary between the harness and any UI
//! (TUI, desktop, web, scripts). It is deliberately smaller than the internal
//! `jcode-protocol`: only curated, stable surface lives here.
//!
//! Design rules (see docs/HARNESS_API_AND_DESKTOP_REWRITE.md):
//! - Every frame is one JSON object on one line (NDJSON).
//! - Every frame carries `v`, the protocol major version.
//! - Clients must ignore unknown fields and skip unknown event kinds
//!   (both enums carry an `Unknown` catch-all via `#[serde(other)]`-style
//!   fallback on deserialization).
//! - Additive changes bump `API_VERSION_MINOR`; breaking changes bump
//!   `API_VERSION_MAJOR` and must be negotiated in the handshake.
#![deny(unsafe_code)]

use serde::{Deserialize, Serialize};

mod client;
mod edit_stats;
mod events;
pub mod inline_html;
pub use edit_stats::{
    SessionEditStats, enrich_sessions_from_edit_stats, enrich_sessions_from_local_edit_stats,
    record_session_edit,
};
mod requests;
mod runtime_commands;
pub use runtime_commands::{RuntimeCommand, RuntimeCommandOutput};
mod sockets;
mod swarm_metadata;
pub mod transcript;

pub use client::{FrameError, HarnessClient, read_frame, write_frame};
pub use events::*;
pub use jcode_applet_types;
pub use jcode_session_types::TurnStopReason;
pub use jcode_side_panel_types::{
    SidePanelPage, SidePanelPageFormat, SidePanelPageSource, SidePanelSnapshot,
};
pub use jcode_usage_types::{ModelUsage, compare_model_usage};
pub use requests::*;
pub use sockets::{
    api_socket_path, check_unix_socket_path_len, ensure_explicit_runtime_dir,
    ensure_private_runtime_dir, ensure_runtime_or_custom_dir,
    ensure_runtime_or_custom_dir_for_root, ensure_runtime_subdir, legacy_socket_path,
    prepare_runtime_dir, resolve_runtime_dir, runtime_dir, validate_runtime_socket_path,
    validate_runtime_socket_path_for_root,
};
pub use swarm_metadata::{
    enrich_sessions_from_local_swarm_state, enrich_sessions_from_swarm_state,
};

#[cfg(test)]
#[path = "harness_api_tests/schema_snapshot.rs"]
mod schema_snapshot_tests;

#[cfg(test)]
#[path = "harness_api_tests/capability_coverage.rs"]
mod capability_coverage_tests;

/// Protocol major version. Breaking changes only.
pub const API_VERSION_MAJOR: u32 = 1;
/// Protocol minor version. Additive changes.
pub const API_VERSION_MINOR: u32 = 17;

/// Envelope wrapping every client-to-server frame.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ClientFrame {
    /// Protocol major version.
    pub v: u32,
    /// Client-chosen id echoed in acks/replies. Monotonic per connection.
    pub id: u64,
    #[serde(flatten)]
    pub request: ApiRequest,
}

/// Envelope wrapping every server-to-client frame.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ServerFrame {
    /// Protocol major version.
    pub v: u32,
    /// The request id this frame replies to, if any. Streaming events that
    /// are not direct replies omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<u64>,
    #[serde(flatten)]
    pub event: ApiEvent,
}

impl ClientFrame {
    pub fn new(id: u64, request: ApiRequest) -> Self {
        Self {
            v: API_VERSION_MAJOR,
            id,
            request,
        }
    }
}

impl ServerFrame {
    pub fn event(event: ApiEvent) -> Self {
        Self {
            v: API_VERSION_MAJOR,
            reply_to: None,
            event,
        }
    }

    pub fn reply(reply_to: u64, event: ApiEvent) -> Self {
        Self {
            v: API_VERSION_MAJOR,
            reply_to: Some(reply_to),
            event,
        }
    }
}
