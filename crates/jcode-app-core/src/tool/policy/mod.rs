//! Purpose: Own revisioned normal/planning session modes and expose the policy guard, grant ceilings and grant store to Registry.
//! Invariants: Disconnect never returns a planning session to normal; native providers with restrictive policy are rejected before launch.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/tool/policy/mod.rs
//! ├── crates/jcode-app-core/src/tool/mod.rs
//! ├── crates/jcode-app-core/src/tool/policy/approval.rs
//! ├── crates/jcode-app-core/src/tool/policy/execution_guard.rs
//! ├── crates/jcode-app-core/src/tool/policy/grant_store.rs
//! ├── crates/jcode-app-core/src/tool/policy/management.rs
//! ├── crates/jcode-app-core/src/tool/policy/roots.rs
//! ├── crates/jcode-app-core/src/tool/policy/sandbox.rs
//! ├── crates/jcode-app-core/src/tool/policy/session.rs
//! ├── crates/jcode-app-core/src/tool/policy/tests.rs
//! ├── external: anyhow [runtime]
//! ├── external: serde [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/tool/policy/mod.rs
//! ├── crates/jcode-app-core/src/tool/mod.rs
//! ├── crates/jcode-app-core/src/tool/policy/approval.rs
//! ├── crates/jcode-app-core/src/tool/policy/approval_tests.rs
//! ├── crates/jcode-app-core/src/tool/policy/execution_guard.rs
//! ├── crates/jcode-app-core/src/tool/policy/grant_store.rs
//! ├── crates/jcode-app-core/src/tool/policy/management.rs
//! └── crates/jcode-app-core/src/tool/policy/tests.rs

mod approval;
mod execution_guard;
pub(crate) use execution_guard::requires_client_approval;
// Issue/revoke have no production caller until the approval broker lands.
#[cfg_attr(not(test), allow(dead_code))]
mod grant_store;
mod management;
// Stage/commit/inherit have no production caller until /add-dir (phase 10).
#[cfg_attr(not(test), allow(dead_code))]
mod roots;
pub(crate) mod sandbox;
pub(crate) use management::McpManagementAction;
mod session;
pub(super) use session::session_tool_policy;
pub(crate) use session::{
    PolicyGrant, SessionToolPolicyRegistration, register_session_tool_policy,
    register_session_tool_policy_with_grant,
};
#[cfg(test)]
pub(crate) use session::{
    clear_session_tool_policy, session_tool_policy_allows_tool_for_test,
    session_tool_policy_revision_for_test, set_session_tool_policy,
};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{LazyLock, RwLock};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionExecutionMode {
    #[default]
    Normal,
    Planning,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ModeRevision {
    pub mode: SessionExecutionMode,
    pub revision: u64,
}

// Retained independently of Agent connection ownership. Disconnect and stale
// Agent destruction must never return a planning session to normal execution.
static MODES: LazyLock<RwLock<HashMap<String, ModeRevision>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

pub fn session_execution_mode(session: &str) -> ModeRevision {
    MODES
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(session)
        .copied()
        .unwrap_or_default()
}

/// The caller must persist this mode with the session before acknowledging it.
/// Restoring a session must install its saved mode before accepting work.
pub fn set_session_execution_mode(session: &str, mode: SessionExecutionMode) -> ModeRevision {
    let mut modes = MODES.write().unwrap_or_else(|e| e.into_inner());
    let state = modes.entry(session.into()).or_default();
    if state.mode != mode {
        state.revision = state
            .revision
            .checked_add(1)
            .expect("policy revision exhausted");
        state.mode = mode;
    }
    *state
}

/// Native providers can perform effects outside Registry. Until a provider has
/// a qualified restrictive execution boundary, reject before launching it.
/// `enforces_planning`: the provider gates its own tools in planning mode.
pub fn ensure_provider_execution_supported(
    session: &str,
    native_effects: bool,
    enforces_planning: bool,
) -> Result<()> {
    anyhow::ensure!(
        !native_effects
            || ((enforces_planning
                || session_execution_mode(session).mode == SessionExecutionMode::Normal)
                && super::session_tool_policy(session).is_none_or(|p| p.allowed_tools.is_none()
                    && p.disabled_tools.is_empty()
                    && p.additional_allowlists.is_empty()
                    && p.grant.as_ref().is_none_or(|grant| !grant.is_restrictive()))
                && !sandbox::required(session)),
        "unsupported_policy_enforcement: provider-owned tools cannot enforce this session policy"
    );
    Ok(())
}

#[cfg(test)]
mod tests;
