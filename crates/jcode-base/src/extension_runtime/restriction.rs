//! Purpose: Represent declared tool restrictions as a ceiling that only narrows the tools exposed to an invocation.
//! Invariants: Composition intersects allowlists and unions denylists; vendor names map to Jcode names and unmapped names stay as written; patterned or argument-scoped rules are rejected rather than ignored.
//! Outbound module/file tree:
//! crates/jcode-base/src/extension_runtime/restriction.rs
//! ├── crates/jcode-provider-core/src/anthropic.rs
//! ├── external: serde_yaml [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/extension_runtime/restriction.rs
//! ├── crates/jcode-base/src/extension_runtime/manifest.rs
//! ├── crates/jcode-base/src/extension_runtime/mod.rs
//! └── crates/jcode-base/src/extension_runtime/publication.rs

use std::collections::BTreeSet;

/// Name-level tool ceiling declared by a contribution. Composition only narrows:
/// allowed sets intersect and denied sets union. It never grants a tool that the
/// caller did not already expose.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolCeiling {
    allowed: Option<BTreeSet<String>>,
    denied: BTreeSet<String>,
}

impl ToolCeiling {
    pub fn new(allowed: Option<BTreeSet<String>>, denied: BTreeSet<String>) -> Self {
        Self { allowed, denied }
    }

    /// None means the contribution declared no allowlist.
    pub fn allowed(&self) -> Option<&BTreeSet<String>> {
        self.allowed.as_ref()
    }

    pub fn denied(&self) -> &BTreeSet<String> {
        &self.denied
    }

    pub fn is_restrictive(&self) -> bool {
        self.allowed.is_some() || !self.denied.is_empty()
    }

    pub fn attenuate(&self, other: &ToolCeiling) -> ToolCeiling {
        let allowed = match (&self.allowed, &other.allowed) {
            (Some(left), Some(right)) => Some(left.intersection(right).cloned().collect()),
            (Some(set), None) | (None, Some(set)) => Some(set.clone()),
            (None, None) => None,
        };
        ToolCeiling {
            allowed,
            denied: self.denied.union(&other.denied).cloned().collect(),
        }
    }

    /// Exact-name match. App-core group aliases such as `mcp` are deliberately not
    /// expanded here, so this result is never wider than the app-core policy guard.
    pub fn permits(&self, tool: &str) -> bool {
        self.allowed.as_ref().is_none_or(|set| set.contains(tool)) && !self.denied.contains(tool)
    }

    /// The subset of the caller's already exposed tools this ceiling leaves visible.
    pub fn expose(&self, available: &[String]) -> Vec<String> {
        let mut tools: Vec<String> = available
            .iter()
            .filter(|tool| self.permits(tool))
            .cloned()
            .collect();
        tools.sort();
        tools.dedup();
        tools
    }
}

/// Parse a declared tool list. Entries that are argument-scoped or patterned,
/// such as `Bash(git:*)` or `mcp__server__*`, cannot be enforced by name-level
/// attenuation and are returned as the error so activation can be blocked.
pub(crate) fn parse_tool_list(value: &serde_yaml::Value) -> Result<BTreeSet<String>, String> {
    let entries: Vec<String> = match value {
        serde_yaml::Value::String(text) => text.split(',').map(|s| s.trim().to_owned()).collect(),
        serde_yaml::Value::Sequence(items) => items
            .iter()
            .map(|item| item.as_str().map(|s| s.trim().to_owned()))
            .collect::<Option<_>>()
            .ok_or_else(|| "tool list entries must be strings".to_owned())?,
        _ => return Err("tool list must be a string or a sequence of strings".to_owned()),
    };
    let mut tools = BTreeSet::new();
    for entry in entries.into_iter().filter(|entry| !entry.is_empty()) {
        if entry.len() > 128
            || !entry
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        {
            return Err(format!(
                "tool rule {entry:?} is argument-scoped or patterned and cannot be enforced by tool-name attenuation"
            ));
        }
        // Vendor names such as `Read` or `Bash` become Jcode names; anything the
        // map does not know stays as written and refresh warns `unknown-tool`.
        tools.insert(jcode_provider_core::anthropic::anthropic_map_tool_name_from_oauth(&entry));
    }
    Ok(tools)
}
