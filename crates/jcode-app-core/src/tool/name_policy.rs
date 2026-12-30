use super::*;

/// The native relay sees no local schemas. Unlike local SDK overrides, neither
/// an enabled list nor a custom tool can grant a built-in across this boundary.
pub(crate) fn hosted_tool_scope(
    session: &str,
    config: &crate::config::ToolConfig,
    sdk: Option<&crate::protocol::SessionToolConfig>,
) -> Result<Option<ToolScope>> {
    let mut policy = SESSION_TOOL_POLICIES
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(session)
        .cloned()
        .unwrap_or_else(|| {
            let selection = config.selection();
            SessionToolPolicy {
                allowed_tools: selection.allowed_tools,
                disabled_tools: selection.disabled_tools,
                ..Default::default()
            }
        });
    let enabled = sdk
        .and_then(|s| s.enabled.as_ref())
        .map(|names| names.iter().cloned().collect());
    for limit in [policy.creation_ceiling, enabled].into_iter().flatten() {
        if let Some(names) = &mut policy.allowed_tools {
            names.retain(|n| limit.contains(n));
        } else {
            policy.allowed_tools = Some(limit);
        }
    }
    if let Some(sdk) = sdk {
        policy.disabled_tools.extend(sdk.disabled.iter().cloned());
    }
    // Local Registry construction skips this tool outside ToolConfig::selection.
    if !config.codemode {
        policy.disabled_tools.insert("codemode".into());
    }
    ToolScope::from_selection(policy.allowed_tools, policy.disabled_tools)
}

impl Registry {
    pub(crate) fn turn_scope(&self) -> Option<Arc<ToolScope>> {
        self.turn_scope.clone()
    }

    pub(crate) fn turn_allows(&self, name: &str) -> bool {
        self.turn_scope
            .as_ref()
            .is_none_or(|scope| scope.permits(name))
    }

    pub(crate) fn check_turn_scope(&self, name: &str) -> Result<()> {
        anyhow::ensure!(
            self.turn_allows(name),
            "Tool '{name}' is not allowed for this turn"
        );
        Ok(())
    }
}

pub(crate) fn tool_name_is_allowed(allowed: &HashSet<String>, name: &str) -> bool {
    allowed.contains(name)
        || (allowed.contains("mcp") && is_mcp_tool_name(name))
        || (name == "mcp" && allowed.iter().any(|tool| is_mcp_tool_name(tool)))
        || (is_fixed_mcp_tool(name) && allowed.iter().any(|tool| tool.starts_with("mcp__")))
}
