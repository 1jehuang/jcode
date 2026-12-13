//! Mapping from Claude Code tool names to jcode tool names.
//!
//! Agent definition files written for Claude Code list tools such as `Read`,
//! `Bash(git push *)` or `Task`. This maps them onto jcode's tools. A
//! specifier in parentheses removes or grants the whole tool, as Claude's own
//! documentation says for `disallowedTools`. Unknown names map to nothing.

/// jcode tool names a Claude tool entry stands for. Empty for unknown names.
pub fn map_claude_tool(entry: &str) -> Vec<String> {
    let name = entry.split('(').next().unwrap_or(entry).trim();
    let mapped: &[&str] = match name {
        "Read" | "read" => &["read"],
        "Write" | "write" => &["write"],
        "Edit" | "MultiEdit" | "edit" => &["edit"],
        "Bash" | "bash" => &["bash"],
        "Grep" | "Glob" | "LS" | "agentgrep" => &["agentgrep"],
        "WebFetch" | "webfetch" => &["webfetch"],
        "WebSearch" | "web_search" | "websearch" => &["websearch"],
        "Task" | "Agent" => &["swarm", "subagent"],
        "TodoWrite" | "TodoRead" | "todo" => &["todo"],
        "NotebookEdit" => &[],
        other if is_mcp_tool_name(other) => return vec![other.to_string()],
        other if is_plain_tool_name(other) && !other.starts_with("mcp__") => {
            return vec![jcode_tool_types::resolve_tool_name(other).to_string()];
        }
        _ => &[],
    };
    mapped.iter().map(|tool| (*tool).to_string()).collect()
}

/// An exact MCP tool name, `mcp__<server>__<tool>`. Server names are
/// configuration keys, so they may carry upper case, `-` and `.`. The entry is
/// kept verbatim and means that one tool only: there is no wildcard or prefix
/// form.
fn is_mcp_tool_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("mcp__") else {
        return false;
    };
    let Some((server, tool)) = rest.split_once("__") else {
        return false;
    };
    !server.is_empty()
        && !tool.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-'))
}

/// jcode tool names are lowercase identifiers. Anything else is not a tool.
fn is_plain_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
}

/// Map a list of entries, de-duplicated, in first-seen order.
pub fn map_claude_tools<'a>(entries: impl IntoIterator<Item = &'a String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for entry in entries {
        for tool in map_claude_tool(entry) {
            if !out.contains(&tool) {
                out.push(tool);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_names_map_to_jcode_tools() {
        assert_eq!(map_claude_tool("Read"), ["read"]);
        assert_eq!(map_claude_tool("MultiEdit"), ["edit"]);
        assert_eq!(map_claude_tool("Glob"), ["agentgrep"]);
        assert_eq!(map_claude_tool("WebSearch"), ["websearch"]);
        assert_eq!(map_claude_tool("Task"), ["swarm", "subagent"]);
        assert_eq!(map_claude_tool("TodoWrite"), ["todo"]);
    }

    #[test]
    fn web_search_spellings_name_the_local_websearch_tool() {
        for entry in ["WebSearch", "web_search", "websearch"] {
            assert_eq!(map_claude_tool(entry), ["websearch"], "{entry}");
        }
    }

    #[test]
    fn exact_mcp_names_are_kept_verbatim() {
        for entry in [
            "mcp__my-server__danger",
            "mcp__Srv.1__Do_It",
            "mcp__s__t__u",
        ] {
            assert_eq!(map_claude_tool(entry), [entry], "{entry}");
        }
        assert_eq!(
            map_claude_tool("mcp__my-server__danger(x)"),
            ["mcp__my-server__danger"]
        );
    }

    #[test]
    fn malformed_mcp_names_are_dropped() {
        for entry in [
            "mcp__x",
            "mcp____t",
            "mcp__s__",
            "mcp__my server__t",
            "mcp__s__t x",
            "mcp__*",
            "mcp__s__*",
            "mcp__s-__t*",
            "MCP__s__t",
        ] {
            assert!(map_claude_tool(entry).is_empty(), "{entry}");
        }
    }

    #[test]
    fn specifier_applies_to_the_whole_tool() {
        assert_eq!(map_claude_tool("Bash(git push *)"), ["bash"]);
    }

    #[test]
    fn jcode_names_pass_through_and_unknown_is_dropped() {
        assert_eq!(map_claude_tool("agentgrep"), ["agentgrep"]);
        assert_eq!(map_claude_tool("shell"), ["bash"]);
        assert!(map_claude_tool("NotebookEdit").is_empty());
        assert!(map_claude_tool("Totally Unknown!").is_empty());
        assert!(map_claude_tool("").is_empty());
    }

    #[test]
    fn list_mapping_dedups_in_order() {
        let entries = [
            "Read".to_string(),
            "Grep".to_string(),
            "read".to_string(),
            "Bash(x)".to_string(),
        ];
        assert_eq!(map_claude_tools(&entries), ["read", "agentgrep", "bash"]);
    }
}
