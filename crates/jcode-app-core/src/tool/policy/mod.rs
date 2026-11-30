//! Session execution restrictions consumed by Registry immediately before dispatch.
//! Dependencies: tool identity resolution and session policy, never client or provider SDKs.
//! Inbound: authenticated session mode setters and Registry admission.

mod management;
pub(crate) use management::McpManagementAction;
mod session;
pub(super) use session::session_tool_policy;
pub(crate) use session::{
    PolicyGrant, SessionToolPolicyRegistration, register_session_tool_policy,
    register_session_tool_policy_with_grant,
};
#[cfg(test)]
pub(crate) use session::{
    clear_session_tool_policy, session_tool_policy_allows_tool_for_test, set_session_tool_policy,
};

use super::{Registry, ToolContext};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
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
pub fn ensure_provider_execution_supported(session: &str, native_effects: bool) -> Result<()> {
    anyhow::ensure!(
        !native_effects
            || (session_execution_mode(session).mode == SessionExecutionMode::Normal
                && super::session_tool_policy(session).is_none_or(|p| p.allowed_tools.is_none()
                    && p.disabled_tools.is_empty()
                    && p.additional_allowlists.is_empty()
                    && p.grant.as_ref().is_none_or(|grant| !grant.is_restrictive()))),
        "unsupported_policy_enforcement: provider-owned tools cannot enforce this session policy"
    );
    Ok(())
}

/// Planning admits only host operations whose implementations inspect local
/// data. Shells, callbacks, MCP declarations and dynamic code have unknown
/// effects. Batch is safe only because every child re-enters Registry.
fn planning_action_allowed(name: &str, input: &Value, custom: bool) -> bool {
    if custom {
        return false;
    }
    match name {
        "read"
        | "agentgrep"
        | "jcode_docs"
        | "conversation_search"
        | "session_search"
        | "batch" => true,
        "memory" => matches!(
            input.get("action").and_then(Value::as_str),
            Some("recall" | "search" | "list" | "related")
        ),
        "skill_manage" => matches!(
            input.get("action").and_then(Value::as_str),
            Some("list" | "read")
        ),
        // Loading skills can expand dynamic capabilities and is not inspection.
        _ => false,
    }
}

impl Registry {
    pub(super) fn admit_session_action(
        &self,
        name: &str,
        input: &Value,
        ctx: &ToolContext,
        custom: bool,
    ) -> Result<()> {
        if let Some(policy) = super::session_tool_policy(&ctx.session_id) {
            anyhow::ensure!(
                policy
                    .allowed_tools
                    .as_ref()
                    .is_none_or(|allowed| self.tool_is_allowed(allowed, name)),
                "Tool '{}' is not allowed",
                name
            );
            anyhow::ensure!(
                !self.tool_is_disabled(&policy.disabled_tools, name),
                "Tool '{}' is disabled",
                name
            );
            for allowed in &policy.additional_allowlists {
                anyhow::ensure!(
                    self.tool_is_allowed(allowed, name),
                    "Tool '{}' is not allowed by SDK restrictions",
                    name
                );
            }
            if let Some(grant) = &policy.grant {
                anyhow::ensure!(
                    grant.allows(name),
                    "Tool '{}' exceeds its immutable grant ceiling",
                    name
                );
            }
        }
        let state = session_execution_mode(&ctx.session_id);
        anyhow::ensure!(
            state.mode != SessionExecutionMode::Planning
                || planning_action_allowed(name, input, custom),
            "planning_policy_denied: tool '{}' has unsupported or mutating effects at revision {}",
            name,
            state.revision
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests;
