use super::*;

impl Agent {
    pub(crate) fn set_creation_tool_allowlist(&mut self, names: Vec<String>) -> Result<()> {
        self.invalidate_sdk_tools();
        self.session.tool_allowlist = Some(names);
        crate::tool::install_creation_ceiling(
            &self.session.id,
            self.session.tool_allowlist.as_deref(),
        );
        self.session.save()?;
        Ok(())
    }

    /// Unlock the tool list so the next API request picks up any new tools.
    /// Called after MCP reload or when the user explicitly wants new tools.
    pub fn unlock_tools(&mut self) {
        if self.locked_tools.is_some() {
            logging::info("Tool list unlocked — next request will pick up current tools");
            self.locked_tools = None;
            self.cache_tracker.reset();
            self.kv_cache_monitor.reset();
        }
        // Allow the late-MCP-registration recheck to fire once for the next
        // snapshot (e.g. after an explicit `mcp` reload).
        self.mcp_late_register_resolved = false;
    }

    /// Unlock tools if a tool execution may have changed the registry
    /// (e.g., mcp connect/disconnect/reload)
    pub(in crate::agent) fn unlock_tools_if_needed(&mut self, tool_name: &str) {
        // Only explicit `eager` exposes per-server definitions in the cached
        // tool list. Every other mode keeps that list fixed (native deferred
        // loading or the `mcp` search/call surface), so an `mcp`
        // connect/disconnect must not unlock it: that would be a needless
        // full prompt-cache miss.
        if tool_name == "mcp" && self.mcp_tools_mode == crate::config::McpToolsMode::Eager {
            self.unlock_tools();
        }
    }
}
