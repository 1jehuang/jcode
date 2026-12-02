//! Purpose: Compose application agents, server, tools and session services over the foundational base crate.
//! Invariants: Foundational public reexports preserve existing crate paths; session identity tracking is process-local and module registration does not authorize requests.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/lib.rs
//! ├── crates/jcode-app-core/src/agent.rs
//! ├── crates/jcode-app-core/src/agents_status.rs
//! ├── crates/jcode-app-core/src/ambient.rs
//! ├── crates/jcode-app-core/src/ambient_runner.rs
//! ├── crates/jcode-app-core/src/ambient_scheduler.rs
//! ├── crates/jcode-app-core/src/build.rs
//! ├── crates/jcode-app-core/src/catchup.rs
//! ├── crates/jcode-app-core/src/channel.rs
//! ├── crates/jcode-app-core/src/mission.rs
//! ├── crates/jcode-app-core/src/mobile_push.rs
//! ├── crates/jcode-app-core/src/network_retry.rs
//! ├── crates/jcode-app-core/src/notifications.rs
//! ├── crates/jcode-app-core/src/overnight.rs
//! ├── crates/jcode-app-core/src/perf.rs
//! ├── crates/jcode-app-core/src/replay.rs
//! ├── crates/jcode-app-core/src/restart_snapshot.rs
//! ├── crates/jcode-app-core/src/running_tool_registry.rs
//! ├── crates/jcode-app-core/src/screen_context.rs
//! ├── crates/jcode-app-core/src/server.rs
//! ├── crates/jcode-app-core/src/server_spawn.rs
//! ├── crates/jcode-app-core/src/serverless_client.rs
//! ├── crates/jcode-app-core/src/serverless_runtime.rs
//! ├── crates/jcode-app-core/src/session_accounts.rs
//! ├── crates/jcode-app-core/src/session_commands/mod.rs
//! ├── crates/jcode-app-core/src/session_effort.rs
//! ├── crates/jcode-app-core/src/session_env.rs
//! ├── crates/jcode-app-core/src/session_launch.rs
//! ├── crates/jcode-app-core/src/session_rebuild.rs
//! ├── crates/jcode-app-core/src/session_window.rs
//! ├── crates/jcode-app-core/src/setup_hints.rs
//! ├── crates/jcode-app-core/src/ssh_remote.rs
//! ├── crates/jcode-app-core/src/startup_profile.rs
//! ├── crates/jcode-app-core/src/stream_batching.rs
//! ├── crates/jcode-app-core/src/tool/mod.rs
//! ├── crates/jcode-app-core/src/turn_cancel_registry.rs
//! ├── crates/jcode-app-core/src/update.rs
//! ├── crates/jcode-app-core/src/wait_registry.rs
//! ├── crates/jcode-base/src/lib.rs
//! ├── crates/jcode-serverless/src/lib.rs
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/lib.rs
//! └── none
#![allow(
    unknown_lints,
    clippy::collapsible_match,
    clippy::manual_checked_ops,
    clippy::unnecessary_sort_by,
    clippy::useless_conversion
)]
// The `swarm` tool's `json!` parameter schema is large; the default macro
// recursion limit (128) is exceeded once more properties are added.
#![recursion_limit = "256"]

//! Application core for jcode (upper layer).
//!
//! This crate holds the server/tool/agent layer and its presentation-adjacent
//! leaves. The foundational layer it builds on (provider, auth, config, session,
//! message, memory, telemetry, ...) lives in the `jcode-base` crate and is
//! re-exported here via `pub use jcode_base::*`, so every existing
//! `crate::<module>` path (e.g. `crate::config`, `crate::provider`) keeps
//! resolving unchanged across this crate and the root `jcode` crate, which in
//! turn re-exports this crate via `pub use jcode_app_core::*`.

// Foundational layer: re-export every `jcode-base` module so `crate::<module>`
// paths resolve here exactly as they did before the split.
pub use jcode_base::*;
pub use jcode_serverless as serverless;
pub mod serverless_client;
pub mod serverless_runtime;

// Upper layer (server / tool / agent and supporting leaves).
pub mod agent;
pub mod ambient;
pub mod ambient_runner;
pub mod ambient_scheduler;
pub mod build;
pub mod catchup;
pub mod channel;
pub use jcode_base::external_auth;
pub mod agents_status;
pub mod mission;
pub mod mobile_push;
pub mod network_retry;
pub mod notifications;
pub mod overnight;
pub mod perf;
pub mod replay;
pub mod restart_snapshot;
pub mod running_tool_registry;
pub mod screen_context;
pub mod server;
pub mod server_spawn;
pub mod session_accounts;
pub mod session_commands;
pub mod session_effort;
pub mod session_env;
pub mod session_launch;
pub mod session_rebuild;
pub mod session_window;
pub mod setup_hints;
pub mod ssh_remote;
pub mod startup_profile;
pub(crate) mod stream_batching;
pub mod tool;
pub mod turn_cancel_registry;
pub mod update;
pub mod wait_registry;

use std::sync::Mutex;

static CURRENT_SESSION_ID: Mutex<Option<String>> = Mutex::new(None);

pub fn set_current_session(session_id: &str) {
    if let Ok(mut guard) = CURRENT_SESSION_ID.lock() {
        *guard = Some(session_id.to_string());
    }
}

pub fn get_current_session() -> Option<String> {
    CURRENT_SESSION_ID.lock().ok()?.clone()
}
