//! Purpose: Expose the shared client-server protocol and register its focused payload modules.
//! Invariants: Public root paths and newline JSON wire contracts remain compatible with existing clients.
//! Outbound module/file tree:
//! crates/jcode-protocol/src/lib.rs
//! ├── crates/jcode-applet-types/src/lib.rs
//! ├── crates/jcode-batch-types/src/lib.rs
//! ├── crates/jcode-message-types/src/lib.rs
//! ├── crates/jcode-plan/src/lib.rs
//! ├── crates/jcode-protocol/src/auth_identity.rs
//! ├── crates/jcode-protocol/src/comm_format.rs
//! ├── crates/jcode-protocol/src/command/mod.rs
//! ├── crates/jcode-protocol/src/history.rs
//! ├── crates/jcode-protocol/src/notifications.rs
//! ├── crates/jcode-protocol/src/plan_status.rs
//! ├── crates/jcode-protocol/src/planning_mode_tests.rs
//! ├── crates/jcode-protocol/src/protocol_memory.rs
//! ├── crates/jcode-protocol/src/protocol_tests.rs
//! ├── crates/jcode-protocol/src/screen.rs
//! ├── crates/jcode-protocol/src/services/mod.rs
//! ├── crates/jcode-protocol/src/swarm_status.rs
//! ├── crates/jcode-protocol/src/transport.rs
//! ├── crates/jcode-protocol/src/wire.rs
//! ├── crates/jcode-selfdev-types/src/lib.rs
//! ├── crates/jcode-session-types/src/lib.rs
//! ├── crates/jcode-side-panel-types/src/lib.rs
//! ├── external: serde [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-protocol/src/lib.rs
//! ├── crates/jcode-app-core/src/ambient/runner_delivery.rs
//! ├── crates/jcode-app-core/src/ambient/runner_live_delivery_tests.rs
//! ├── crates/jcode-app-core/src/server/client_lifecycle.rs
//! └── crates/jcode-app-core/src/server/client_lifecycle_tests.rs

use serde::{Deserialize, Serialize};

mod auth_identity;
mod comm_format;
pub mod command;
mod history;
#[path = "protocol_memory.rs"]
mod memory_snapshots;
mod notifications;
mod plan_status;
mod screen;
pub mod services;
mod swarm_status;
mod transport;
mod wire;

pub use auth_identity::{
    AuthChanged, AuthCredentialSource, AuthMethod, AuthProviderId, CatalogNamespace,
    ProviderOAuthEmail, RuntimeProviderKey,
};
pub use comm_format::*;
pub use history::{
    HistoryBase, HistoryFingerprinter, HistoryMessage, HistoryMessageRef,
    RECENT_HISTORY_MARKER_PREFIX, history_images_fingerprint, history_prefix_fingerprint,
};
pub use jcode_message_types::ask_user::{AskUserAnswer, AskUserOption, AskUserQuestion};
pub use jcode_session_types::{
    RewindCheckpoint, RewindMode, RewindResult, RewindTargetKind, TurnStopReason,
};
pub use memory_snapshots::{
    MemoryActivitySnapshot, MemoryPipelineSnapshot, MemoryStateSnapshot, MemoryStepResultSnapshot,
    MemoryStepStatusSnapshot,
};
pub use notifications::{FeatureToggle, NotificationType};
pub use plan_status::PlanGraphStatus;
pub use screen::*;
pub use swarm_status::{
    AgentInfo, AgentStatusSnapshot, AwaitedMemberStatus, ContextEntry, SessionActivitySnapshot,
    SwarmChannelInfo, SwarmInfo, SwarmLiveStatus, SwarmMemberRuntime, SwarmMemberStatus,
    SwarmTodoItem, SwarmToolIntent, SwarmToolProgress, ToolCallSummary,
};
pub use transport::{decode_request, encode_event, encode_event_into};
pub use wire::{
    AccountUsageRecovery, AccountUsageSnapshot, AccountUsageWindow, Request, ServerEvent,
    SessionAccountInfo, SessionToolConfig, SessionToolDefinition, TurnIdentity,
};

// The existing wire module consumes these imports through its parent scope.
use jcode_batch_types::BatchProgress;
use jcode_message_types::InputShellResult;
use jcode_plan::PlanItem;
use jcode_side_panel_types::{SidePanelSnapshot, snapshot_is_empty};

fn applets_is_empty(applets: &jcode_applet_types::AgentApplets) -> bool {
    applets.instances.is_empty()
}

fn default_model_direction() -> i8 {
    1
}

/// `Pong.capabilities` entry of servers that accept `Request::ClientFocus`.
pub const CLIENT_FOCUS_CAPABILITY: &str = "client_focus";
/// `Pong.capabilities` entry of servers that apply `Request::Compact.focus`.
pub const COMPACT_FOCUS_CAPABILITY: &str = "compact_focus";

pub type ReloadRecoverySnapshot = jcode_selfdev_types::ReloadRecoveryDirective;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptMode {
    Insert,
    Append,
    Replace,
    #[default]
    Send,
}

/// Push-to-talk state captured outside the TUI, shown in the target status line.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum VoiceActivity {
    /// Microphone open. RMS levels run oldest first. Live is the partial transcript.
    Recording {
        #[serde(default)]
        elapsed_ms: u64,
        #[serde(default)]
        levels: Vec<f32>,
        #[serde(default)]
        live: String,
    },
    /// Key released, waiting for the final transcript.
    Transcribing {
        #[serde(default)]
        live: String,
    },
    /// Capture ended. Clears the indicator.
    Idle,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CommDeliveryMode {
    Notify,
    Interrupt,
    Wake,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TokenUsageTotals {
    /// Full prompt tokens for requests with cache telemetry. None means legacy
    /// records lack per-request accounting, not that the total is zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_prompt_tokens: Option<u64>,
    pub messages_with_token_usage: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Input tokens from requests where the provider reported cache telemetry.
    pub cache_reported_input_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub cache_creation_input_tokens: u64,
}

#[cfg(test)]
mod planning_mode_tests;

#[cfg(test)]
#[path = "protocol_tests.rs"]
mod tests;
