//! Purpose: Classify every executable tool by admission category and admit actions against current session policy immediately before dispatch.
//! Invariants: Registry calls the guard on final transformed arguments with no await before dispatch; uncategorized and custom tools are denied in planning; model-supplied fields never grant authority; only a stored human grant overrides session-list denials, consumed at the final pass, never past the immutable grant ceiling or planning.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/tool/policy/execution_guard.rs
//! ├── crates/jcode-app-core/src/tool/mod.rs
//! ├── crates/jcode-app-core/src/tool/policy/grant_store.rs
//! ├── crates/jcode-app-core/src/tool/policy/mod.rs
//! ├── crates/jcode-app-core/src/tool/policy/roots.rs
//! ├── crates/jcode-app-core/src/tool/policy/sandbox.rs
//! ├── crates/jcode-app-core/src/tool/policy/session.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── external: anyhow [runtime]
//! ├── external: serde_json [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/tool/policy/execution_guard.rs
//! ├── crates/jcode-app-core/src/tool/policy/approval.rs
//! ├── crates/jcode-app-core/src/tool/policy/approval_tests.rs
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
    if is_claude_code_plan_file(name, input) {
        return true;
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

/// Claude Code's plan mode saves its plan as `<CLAUDE_CONFIG_DIR>/plans/*.md`
/// through jcode's file tools; planning allows exactly that file and no other.
/// shortcut: a custom `plansDirectory` setting is not followed; read Claude's settings if users set one.
fn is_claude_code_plan_file(name: &str, input: &Value) -> bool {
    use std::path::{Component, Path};
    if !matches!(name, "write" | "edit") {
        return false;
    }
    let Some(path) = input
        .get("file_path")
        .and_then(Value::as_str)
        .map(Path::new)
    else {
        return false;
    };
    if !path.is_absolute()
        || path.components().any(|c| c == Component::ParentDir)
        || path.extension().and_then(|ext| ext.to_str()) != Some("md")
        || std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
    {
        return false;
    }
    let Some(parent) = path.parent() else {
        return false;
    };
    crate::config::config()
        .provider
        .claude_code
        .effective_instances()
        .iter()
        .filter_map(|instance| instance.resolved_home())
        .chain(dirs::home_dir().map(|home| home.join(".claude")))
        .any(|home| parent == home.join("plans"))
}

/// Calls an attached approving client must allow first: everything planning
/// denies except session-local bookkeeping (todo, ask_user, panels).
pub(crate) fn requires_client_approval(name: &str, input: &Value, custom: bool) -> bool {
    !planning_action_allowed(name, input, custom)
        && (custom || admission_category(name) != Some(AdmissionCategory::SessionState))
}

impl Registry {
    /// The single admission guard. Registry calls it at entry to fail fast and
    /// again on the final transformed arguments with no await before dispatch.
    /// It reads only current session state and the arguments: model-supplied
    /// fields such as `justification` or `confirmed` never grant authority.
    ///
    /// A denial by the session lists can be overridden by a human-approved
    /// grant in the durable store. The entry pass only checks that a live grant
    /// for this tool exists; the final pass (`final_dispatch`) consumes it
    /// against the final arguments, so a one-use grant admits exactly one call.
    /// The immutable grant ceiling and planning mode still apply.
    pub(in crate::tool) fn admit_session_action(
        &self,
        name: &str,
        input: &Value,
        ctx: &ToolContext,
        custom: bool,
        final_dispatch: bool,
    ) -> Result<()> {
        let policy = super::session_tool_policy(&ctx.session_id);
        if let Some(policy) = &policy
            && let Err(denied) = self.admit_session_lists(name, policy)
        {
            let ceiling = policy.grant.as_ref();
            let approved = if final_dispatch {
                grant_store()
                    .and_then(|store| store.consume(&ctx.session_id, name, input, ceiling, now()))
                    .is_ok_and(|grant| grant.is_some())
            } else {
                ceiling.is_none_or(|ceiling| ceiling.allows(name))
                    && grant_store()
                        .and_then(|store| store.active(now()))
                        .is_ok_and(|grants| {
                            grants.iter().any(|grant| {
                                grant.tool == name
                                    && grant
                                        .session_id
                                        .as_deref()
                                        .is_none_or(|session| session == ctx.session_id)
                            })
                        })
            };
            anyhow::ensure!(approved, denied);
        }
        if let Some(grant) = policy.as_ref().and_then(|policy| policy.grant.as_ref()) {
            anyhow::ensure!(
                grant.allows(name),
                "Tool '{}' exceeds its immutable grant ceiling",
                name
            );
        }
        // Under a required OS sandbox, effects the shell sandbox cannot contain
        // are refused, and in-process writes must stay inside the boundary.
        let sandboxed = super::sandbox::required(&ctx.session_id);
        anyhow::ensure!(
            !sandboxed || !super::sandbox::uncontained_tool(name, custom),
            "sandbox_required_uncontained: tool '{}' has effects outside the OS sandbox",
            name
        );
        let file_path = input.get("file_path").and_then(Value::as_str);
        if sandboxed && matches!(name, "write" | "edit") {
            let path = ctx.resolve_path(std::path::Path::new(file_path.unwrap_or_default()));
            let wd = ctx.working_dir.as_deref();
            anyhow::ensure!(
                file_path.is_some() && super::sandbox::write_contained(&ctx.session_id, wd, &path),
                "sandbox_required_uncontained: '{}' is outside the working dir and write roots",
                path.display()
            );
        }
        // Explicit file-tool paths obey session roots; no roots means no change.
        // The admitted working directory stays writable.
        if let Some(path) = file_path
            && matches!(name, "read" | "write" | "edit")
        {
            let path = ctx.resolve_path(std::path::Path::new(path));
            let write = name != "read";
            let in_cwd = !path
                .components()
                .any(|c| c == std::path::Component::ParentDir)
                && ctx
                    .working_dir
                    .as_ref()
                    .is_some_and(|wd| path.starts_with(wd));
            anyhow::ensure!(
                in_cwd || super::roots::roots_allow(&ctx.session_id, &path, write) != Some(false),
                "roots_denied: '{}' is outside this session's {} roots",
                path.display(),
                if write { "write" } else { "read" }
            );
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

    /// Session allowlist, disabled list and SDK overlays: the checks a
    /// human-approved stored grant may override.
    fn admit_session_lists(
        &self,
        name: &str,
        policy: &super::session::SessionToolPolicy,
    ) -> Result<()> {
        {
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
        }
        Ok(())
    }
}

/// Durable human-approval store under the Jcode home.
pub(super) fn grant_store_path() -> Result<std::path::PathBuf> {
    Ok(crate::storage::jcode_dir()?
        .join("policy")
        .join("grants.json"))
}

/// A missing store holds no grants; bail before locking so a denial never creates it.
fn grant_store() -> Result<super::grant_store::GrantStore> {
    let path = grant_store_path()?;
    anyhow::ensure!(path.exists(), "no grant store");
    Ok(super::grant_store::GrantStore::open(path))
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}
