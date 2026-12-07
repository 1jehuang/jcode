use super::*;

/// Cap on tools listed in one late-MCP transcript announcement.
pub(super) const MAX_ANNOUNCED_MCP_TOOLS: usize = 64;
/// Per-tool description budget in the late MCP announcement.
pub(super) const MAX_ANNOUNCED_DESCRIPTION_CHARS: usize = 120;

/// Split a registry key `mcp__<server>__<tool>` into (server, tool).
/// Server names cannot contain `__`, so the first separator is the split.
pub(super) fn split_mcp_dispatch_name(name: &str) -> (&str, &str) {
    name.strip_prefix("mcp__")
        .and_then(|rest| rest.split_once("__"))
        .unwrap_or(("", name))
}

/// Stable header of the late-MCP transcript announcement; used to recognize
/// earlier announcements when a session is restored.
pub(super) const LATE_MCP_ANNOUNCEMENT_MARKER: &str = "New MCP tools are available.";

/// Stable header of the late-skill transcript announcement; used to recognize
/// earlier announcements when a session is restored.
pub(super) const LATE_SKILL_ANNOUNCEMENT_MARKER: &str = "New skills were installed.";
