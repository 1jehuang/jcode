//! Purpose: Own ambient session registration and admission to ambient-only permission workflows.
//! Invariants: Registration is process-local; poisoned registry locks deny admission and public registration behavior remains unchanged.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/tool/ambient/session_registry.rs
//! ├── crates/jcode-app-core/src/tool/mod.rs
//! ├── external: anyhow [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/tool/ambient/session_registry.rs
//! ├── crates/jcode-app-core/src/ambient/runner_cycle.rs
//! ├── crates/jcode-app-core/src/tool/ambient.rs
//! └── crates/jcode-app-core/src/tool/ambient/permission.rs

use crate::tool::ToolContext;
use anyhow::Result;
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

/// Session IDs currently allowed to use ambient-only permission workflows.
static AMBIENT_SESSION_IDS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn ambient_session_ids() -> &'static Mutex<HashSet<String>> {
    AMBIENT_SESSION_IDS.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Mark a session ID as ambient-enabled for ambient-only tooling.
pub fn register_ambient_session(session_id: impl Into<String>) {
    if let Ok(mut ids) = ambient_session_ids().lock() {
        ids.insert(session_id.into());
    }
}

/// Remove a session ID from the ambient-enabled set.
pub fn unregister_ambient_session(session_id: &str) {
    if let Ok(mut ids) = ambient_session_ids().lock() {
        ids.remove(session_id);
    }
}

pub(super) fn is_ambient_session_registered(session_id: &str) -> bool {
    ambient_session_ids()
        .lock()
        .map(|ids| ids.contains(session_id))
        .unwrap_or(false)
}

pub(super) fn ensure_ambient_session(ctx: &ToolContext) -> Result<()> {
    if is_ambient_session_registered(&ctx.session_id) {
        Ok(())
    } else {
        anyhow::bail!(
            "request_permission is only available to ambient sessions (session '{}')",
            ctx.session_id
        )
    }
}
