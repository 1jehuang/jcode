//! Declarative agentic modes (`[modes.<name>]` in `config.toml`).
//!
//! Lets users run `jcode` beyond software engineering — e.g. scientific
//! `research` or `daily` executive/knowledge workflows — by bundling a domain
//! system-prompt overlay, tool policy (`tool_profile` / `tool_allowlist` /
//! `read_only`), MCP exposure mode, optional model/provider defaults,
//! approval-gated tools, and optional token/cost caps under one named mode.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Configuration for a named agentic mode (`[modes.<name>]`).
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct AgentModeConfig {
    /// Short human-readable description shown in pickers and help output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Tool exposure profile (`full`, `minimal`/`lite`, or `none`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_profile: Option<String>,
    /// Explicit canonical tool allow-list. When combined with `read_only = true`,
    /// the effective allow-list is the intersection with `["read", "agentgrep"]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_allowlist: Option<Vec<String>>,
    /// Restrict built-in tools to read-only inspection (`read`, `agentgrep`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
    /// MCP tool exposure mode (`auto`, `eager`, `deferred`, or `on-demand`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_tools: Option<String>,
    /// Default provider or named `[providers.<name>]` profile for this mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Default model identifier for this mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Default reasoning effort (`low`, `medium`, `high`, etc.) for this mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// Domain instructions appended to the assembled system prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt_append: Option<String>,
    /// Tools that require explicit user confirmation before executing
    /// (e.g. `send_email`, `calendar_write`, `git_push`, `bash`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub require_approval_tools: Vec<String>,
    /// Optional hard token cap per session/run in this mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    /// Optional hard USD cost cap per session/run in this mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_usd: Option<f64>,
}

impl AgentModeConfig {
    /// Merge `overlay` onto `self`, keeping base fields wherever `overlay` leaves them unset.
    pub fn merged_with(&self, overlay: &Self) -> Self {
        Self {
            description: overlay
                .description
                .clone()
                .or_else(|| self.description.clone()),
            tool_profile: overlay
                .tool_profile
                .clone()
                .or_else(|| self.tool_profile.clone()),
            tool_allowlist: overlay
                .tool_allowlist
                .clone()
                .or_else(|| self.tool_allowlist.clone()),
            read_only: self.read_only || overlay.read_only,
            mcp_tools: overlay.mcp_tools.clone().or_else(|| self.mcp_tools.clone()),
            provider: overlay.provider.clone().or_else(|| self.provider.clone()),
            model: overlay.model.clone().or_else(|| self.model.clone()),
            reasoning_effort: overlay
                .reasoning_effort
                .clone()
                .or_else(|| self.reasoning_effort.clone()),
            system_prompt_append: overlay
                .system_prompt_append
                .clone()
                .or_else(|| self.system_prompt_append.clone()),
            require_approval_tools: if overlay.require_approval_tools.is_empty() {
                self.require_approval_tools.clone()
            } else {
                overlay.require_approval_tools.clone()
            },
            max_tokens: overlay.max_tokens.or(self.max_tokens),
            max_cost_usd: overlay.max_cost_usd.or(self.max_cost_usd),
        }
    }

    /// Compute the effective tool allow-list ceiling matching `HARNESS_TOOL_POLICY.md`.
    pub fn effective_tool_allowlist(&self) -> Option<Vec<String>> {
        if !self.read_only {
            return self.tool_allowlist.clone();
        }
        Some(
            ["read", "agentgrep"]
                .into_iter()
                .filter(|name| {
                    self.tool_allowlist
                        .as_ref()
                        .is_none_or(|list| list.iter().any(|s| s.eq_ignore_ascii_case(name)))
                })
                .map(str::to_owned)
                .collect(),
        )
    }

    /// Returns `true` if `tool_name` requires explicit user approval in this mode.
    pub fn requires_approval(&self, tool_name: &str) -> bool {
        let needle = tool_name.trim();
        self.require_approval_tools
            .iter()
            .any(|t| t.trim().eq_ignore_ascii_case(needle))
    }
}

/// Built-in starter presets (`coding`, `research`, `daily`).
///
/// Users can select these out of the box (`--mode research`) or partially
/// override any field under `[modes.research]` / `[modes.daily]` in `config.toml`.
pub fn builtin_mode_presets() -> BTreeMap<String, AgentModeConfig> {
    let mut presets = BTreeMap::new();

    presets.insert(
        "coding".to_string(),
        AgentModeConfig {
            description: Some("Default software-engineering harness".to_string()),
            ..Default::default()
        },
    );

    presets.insert(
        "research".to_string(),
        AgentModeConfig {
            description: Some(
                "Scientific research, literature synthesis, data analysis & manuscript drafting"
                    .to_string(),
            ),
            tool_profile: Some("full".to_string()),
            mcp_tools: Some("on-demand".to_string()),
            system_prompt_append: Some(
                "Research mode: prioritize verifiable measurements, exact file/data provenance, \
                 and reproducible commands. Never fabricate citations, DOIs, or metrics; state \
                 assumptions, sample sizes, and uncertainty explicitly."
                    .to_string(),
            ),
            require_approval_tools: vec!["send_email".to_string(), "git_push".to_string()],
            ..Default::default()
        },
    );

    presets.insert(
        "daily".to_string(),
        AgentModeConfig {
            description: Some(
                "Daily operations, email triage, scheduling & plain-language decision briefs"
                    .to_string(),
            ),
            tool_allowlist: Some(vec![
                "read".to_string(),
                "agentgrep".to_string(),
                "webfetch".to_string(),
                "websearch".to_string(),
            ]),
            mcp_tools: Some("on-demand".to_string()),
            system_prompt_append: Some(
                "Daily-life mode: answer in concise, plain language. For decisions, clearly \
                 state what it is, what changes, what it costs, and what happens if nothing is \
                 done. Always draft external messages or calendar mutations for explicit review \
                 before sending."
                    .to_string(),
            ),
            require_approval_tools: vec![
                "send_email".to_string(),
                "calendar_write".to_string(),
                "bash".to_string(),
            ],
            ..Default::default()
        },
    );

    presets
}

/// Resolve a named mode against built-in presets and user-defined `[modes.<name>]`.
///
/// Lookup is case-insensitive. If a user defines `[modes.research]`, its fields
/// overlay the built-in `research` preset rather than discarding unset defaults.
pub fn resolve_mode(
    name: &str,
    user_modes: &BTreeMap<String, AgentModeConfig>,
) -> Option<(String, AgentModeConfig)> {
    let key = name.trim().to_ascii_lowercase();
    if key.is_empty() {
        return None;
    }
    let builtins = builtin_mode_presets();
    let base = builtins.get(&key);
    let user = user_modes
        .iter()
        .find(|(k, _)| k.trim().eq_ignore_ascii_case(&key))
        .map(|(_, v)| v);

    match (base, user) {
        (Some(b), Some(u)) => Some((key, b.merged_with(u))),
        (Some(b), None) => Some((key, b.clone())),
        (None, Some(u)) => Some((key, u.clone())),
        (None, None) => None,
    }
}

/// List all available modes (built-ins merged with any user overrides and custom modes).
pub fn list_available_modes(
    user_modes: &BTreeMap<String, AgentModeConfig>,
) -> BTreeMap<String, AgentModeConfig> {
    let mut all = builtin_mode_presets();
    for (name, cfg) in user_modes {
        let key = name.trim().to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        if let Some(existing) = all.get(&key) {
            all.insert(key, existing.merged_with(cfg));
        } else {
            all.insert(key, cfg.clone());
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_presets_include_coding_research_and_daily() {
        let presets = builtin_mode_presets();
        assert!(presets.contains_key("coding"));
        assert!(presets.contains_key("research"));
        assert!(presets.contains_key("daily"));

        let research = &presets["research"];
        assert_eq!(research.mcp_tools.as_deref(), Some("on-demand"));
        assert!(research.requires_approval("send_email"));
        assert!(!research.requires_approval("read"));

        let daily = &presets["daily"];
        assert!(daily.requires_approval("bash"));
        assert!(daily.requires_approval("SEND_EMAIL"));
        assert_eq!(
            daily.effective_tool_allowlist().as_deref(),
            Some(
                &[
                    "read".to_string(),
                    "agentgrep".to_string(),
                    "webfetch".to_string(),
                    "websearch".to_string()
                ][..]
            )
        );
    }

    #[test]
    fn user_override_merges_cleanly_onto_builtin_preset() {
        let mut user_modes = BTreeMap::new();
        user_modes.insert(
            "research".to_string(),
            AgentModeConfig {
                model: Some("gpt-6.2-astra".to_string()),
                max_tokens: Some(120_000),
                ..Default::default()
            },
        );
        let (name, resolved) = resolve_mode("Research", &user_modes).expect("research mode");
        assert_eq!(name, "research");
        assert_eq!(resolved.model.as_deref(), Some("gpt-6.2-astra"));
        assert_eq!(resolved.max_tokens, Some(120_000));
        // Inherited from built-in preset
        assert_eq!(resolved.mcp_tools.as_deref(), Some("on-demand"));
        assert!(resolved.requires_approval("send_email"));
    }

    #[test]
    fn read_only_intersects_with_explicit_tool_allowlist() {
        let cfg = AgentModeConfig {
            read_only: true,
            tool_allowlist: Some(vec!["bash".to_string(), "read".to_string()]),
            ..Default::default()
        };
        assert_eq!(
            cfg.effective_tool_allowlist(),
            Some(vec!["read".to_string()])
        );
    }

    #[test]
    fn custom_mode_deserializes_from_json() {
        let raw = r#"{
            "description": "Field hydrology notebook",
            "mcp_tools": "on-demand",
            "read_only": true,
            "max_cost_usd": 2.5,
            "require_approval_tools": ["send_email"]
        }"#;
        let parsed: AgentModeConfig = serde_json::from_str(raw).expect("parse mode json");
        assert!(parsed.read_only);
        assert_eq!(parsed.max_cost_usd, Some(2.5));
        assert_eq!(
            parsed.effective_tool_allowlist(),
            Some(vec!["read".to_string(), "agentgrep".to_string()])
        );
    }
}
