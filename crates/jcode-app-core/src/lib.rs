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
mod serverless_todos;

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
pub mod jarvis_voice;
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
pub mod session_effort;
pub mod session_env;
pub mod session_launch;
pub mod session_policy;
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

/// Create a test runtime dir owner-only. `ensure_runtime_dir` refuses a dir
/// open to group or others, and tempfile's dirs follow the umask.
#[cfg(test)]
pub(crate) fn private_runtime_dir_for_tests(path: impl AsRef<std::path::Path>) {
    let path = path.as_ref();
    std::fs::create_dir_all(path).expect("create test runtime dir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .expect("chmod test runtime dir 0700");
    }
}
