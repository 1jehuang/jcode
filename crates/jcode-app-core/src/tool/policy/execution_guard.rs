//! Purpose: Classify every executable tool by admission category and admit actions against current session policy immediately before dispatch.
//! Invariants: Registry calls the guard on final transformed arguments with no await before dispatch; uncategorized and custom tools are denied in planning; model-supplied fields never grant authority.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/tool/policy/execution_guard.rs
//! ├── crates/jcode-app-core/src/tool/mod.rs
//! ├── crates/jcode-app-core/src/tool/policy/mod.rs
//! ├── crates/jcode-app-core/src/tool/policy/session.rs
//! ├── external: anyhow [runtime]
//! └── external: serde_json [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/tool/policy/execution_guard.rs
//! ├── crates/jcode-app-core/src/tool/policy/guard_tests.rs
//! └── crates/jcode-app-core/src/tool/policy/mod.rs

use super::super::{Registry, ToolContext};
use super::{SessionExecutionMode, session_execution_mode};
use anyhow::Result;
use serde_json::Value;

/// Declared effect class of a registered executable adapter. Every built-in
/// tool name must map to one; `guard_tests` enumerates the real Registry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AdmissionCategory {
    /// Host-implemented local inspection with no workspace or external effect.
    Inspect,
    /// Inspection only for the listed `action` values; other actions mutate.
    InspectActions(&'static [&'static str]),
    /// Fans out children that each re-enter `Registry::execute` and this guard.
    NestedRegistry,
    /// Creates, edits or deletes workspace files.
    WorkspaceWrite,
    /// Spawns or drives processes, applications or the desktop.
    Process,
    /// Contacts network services.
    Network,
    /// Acts on a user account or external messaging channel.
    ExternalAccount,
    /// Dispatches to MCP servers whose declared effects are untrusted.
    Mcp,
    /// Starts agents, scripts or scheduled work that run later or elsewhere.
    Delegation,
    /// Session-local presentation and bookkeeping state.
    SessionState,
    /// Controls the Jcode host build, debug socket or ambient permissions.
    HostControl,
}

/// Category of a resolved registry name. `None` means uncategorized: planning
/// denies it, and the coverage test rejects it for every built-in tool.
pub(crate) fn admission_category(name: &str) -> Option<AdmissionCategory> {
    use AdmissionCategory::*;
    Some(match name {
        "read" | "agentgrep" | "jcode_docs" | "conversation_search" | "session_search" => Inspect,
        "memory" => InspectActions(&["recall", "search", "list", "related"]),
        // Loading skills can expand dynamic capabilities and is not inspection.
        "skill_manage" => InspectActions(&["list", "read"]),
        "batch" => NestedRegistry,
        "write" | "edit" | "apply_patch" => WorkspaceWrite,
        "bash" | "bg" | "lsp" | "open" | "macos_computer_use" => Process,
        "browser" | "webfetch" | "websearch" | "maintainer_feedback" | "integration_tools" => {
            Network
        }
        "gmail" | "calendar" | "send_message" => ExternalAccount,
        "mcp" | "mcp_search" | "mcp_call" => Mcp,
        name if name.starts_with("mcp__") => Mcp,
        "swarm" | "codemode" | "schedule" | "schedule_ambient" => Delegation,
        "todo" | "side_panel" | "panel" | "load_tools" | "ask_user" | "user_response"
        | "applet" | "end_ambient_cycle" => SessionState,
        "selfdev" | "desktop_selfdev" | "debug_socket" | "request_permission" => HostControl,
        _ => return None,
    })
}

/// Planning admits only categories whose implementations inspect local data.
/// Shells, callbacks, MCP declarations and dynamic code have unknown effects.
pub(super) fn planning_action_allowed(name: &str, input: &Value, custom: bool) -> bool {
    if custom {
        return false;
    }
    match admission_category(name) {
        Some(AdmissionCategory::Inspect | AdmissionCategory::NestedRegistry) => true,
        Some(AdmissionCategory::InspectActions(actions)) => input
            .get("action")
            .and_then(Value::as_str)
            .is_some_and(|action| actions.contains(&action)),
        _ => false,
    }
}

impl Registry {
    /// The single admission guard. Registry calls it at entry to fail fast and
    /// again on the final transformed arguments with no await before dispatch.
    /// It reads only current session state and the arguments: model-supplied
    /// fields such as `justification` or `confirmed` never grant authority.
    pub(in crate::tool) fn admit_session_action(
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
