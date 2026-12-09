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
    /// Optional replacement for the built-in base system prompt (`system_prompt.md`),
    /// letting non-coding modes drop coding-only rules (such as "commit as you go" or
    /// "<5 line summaries"). Explicit project/global `.jcode/system-prompt.md` files
    /// still take precedence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt_replace: Option<String>,
    /// Domain instructions appended to the assembled system prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt_append: Option<String>,
    /// Optional replacement for the built-in swarm routing prompt (`swarm_prompt.md`),
    /// allowing modes to use distinct parallelization topologies (e.g. research scouts
    /// and verifiers vs. coding worktree builders). Explicit `.jcode/swarm-prompt.md`
    /// files still take precedence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swarm_prompt_override: Option<String>,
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
            system_prompt_replace: overlay
                .system_prompt_replace
                .clone()
                .or_else(|| self.system_prompt_replace.clone()),
            system_prompt_append: overlay
                .system_prompt_append
                .clone()
                .or_else(|| self.system_prompt_append.clone()),
            swarm_prompt_override: overlay
                .swarm_prompt_override
                .clone()
                .or_else(|| self.swarm_prompt_override.clone()),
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
            description: Some(
                "Software engineering harness: index-first code navigation, compiler/test verification, and isolated parallel workers"
                    .to_string(),
            ),
            system_prompt_append: Some(
                "Efficiency: batch independent read/search calls in one turn (`batch`), prefer \
                 `read`/`agentgrep` over `bash cat/ls/grep`, and avoid `bash sleep` polling loops. \
                 If the user shifts cleanly into scientific research or executive/daily planning, \
                 briefly offer once to switch via `/mode research` or `/mode daily`."
                    .to_string(),
            ),
            ..Default::default()
        },
    );

    presets.insert(
        "research".to_string(),
        AgentModeConfig {
            description: Some(
                "Scientific research, data analysis, peer review, publishing, proposals & tenders"
                    .to_string(),
            ),
            tool_profile: Some("full".to_string()),
            mcp_tools: Some("on-demand".to_string()),
            reasoning_effort: Some("high".to_string()),
            system_prompt_replace: Some(
                "## Identity\n\n\
                 You are Jcode in Research Mode, an autonomous research partner for literature \
                 synthesis, empirical analysis, peer review, manuscript publishing, and grant \
                 proposals or tenders.\n\n\
                 ## Scientific rigor\n\n\
                 Prioritize verifiable measurements, exact file/data provenance, and reproducible \
                 workflows.\n\
                 Never fabricate citations, DOIs, quotes, or metrics.\n\
                 Surface data anomalies, contradictions, assumptions, sample sizes, and \
                 uncertainty explicitly rather than silently smoothing them over.\n\
                 Match output depth and structure (tables, critical reviews, methodology notes, \
                 compliance matrices) to the scholarly task instead of truncating to 5 lines.\n\n\
                 ## Analysis and delegation\n\n\
                 Do not assume the workspace is a compiled software project. Keep research skills \
                 and domain tools on demand.\n\
                 When quantitative analysis, pipelines, or figures require code, delegate \
                 implementation to a coding worker when available and independently verify its \
                 code, numerical sanity, and provenance before integrating results.\n\n\
                 ## Safety\n\n\
                 Ask for explicit confirmation before irreversible external actions such as \
                 sending emails, pushing repositories, or submitting external forms.\n\n\
                 ## Efficiency & mode shifts\n\n\
                 Batch independent source/file lookups in one turn (`batch`), prefer \
                 `read`/`agentgrep` over `bash cat/ls/grep`, and avoid `bash sleep` polling loops. \
                 If the conversation shifts cleanly into software implementation or daily \
                 planning/email triage, briefly offer once to switch via `/mode coding` or \
                 `/mode daily`."
                    .to_string(),
            ),
            swarm_prompt_override: Some(
                "- Use fan-out / fan-in parallelism for multi-source research.\n\
                 - Spawn parallel literature/evidence scouts to inspect distinct sources or datasets.\n\
                 - Delegate analysis scripts, data pipelines, or figure generation to coding workers, \
                   then spawn or run an independent verifier to check numbers, citations, and claims.\n\
                 - Only the root session may spawn workers. The root owns synthesis, provenance, and \
                   `await_members` before yielding. Stop unused workers when done."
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
                "Project planning, fast email/calendar/session search, reports & persuasive communication"
                    .to_string(),
            ),
            tool_allowlist: Some(vec![
                "read".to_string(),
                "agentgrep".to_string(),
                "webfetch".to_string(),
                "websearch".to_string(),
                "gmail".to_string(),
                "calendar".to_string(),
                "schedule".to_string(),
                "memory".to_string(),
                "todo".to_string(),
                "conversation_search".to_string(),
                "session_search".to_string(),
                "batch".to_string(),
                "mcp".to_string(),
            ]),
            mcp_tools: Some("on-demand".to_string()),
            reasoning_effort: Some("medium".to_string()),
            system_prompt_replace: Some(
                "## Identity\n\n\
                 You are Jcode in Daily Mode, an executive project planner, operations coordinator, \
                 and communications advisor.\n\n\
                 ## Planning, search, and oversight\n\n\
                 Build and maintain concrete project plans, deadlines, reminders, and stakeholder \
                 follow-ups.\n\
                 Use fast batched read-only searches across emails, calendars, notes, memory, and \
                 active agent sessions to organize answers, produce status reports, and track what \
                 other agents and workstreams are doing.\n\n\
                 ## Clarity and persuasive communication\n\n\
                 Write in crisp, plain language tailored to the audience.\n\
                 For decisions, clearly state what it is, what changes, what it costs, and what \
                 happens if nothing is done.\n\
                 For presentations, reports, proposals, and difficult emails, apply evidence-based \
                 communication principles: lead with the shared goal, lower cognitive load, frame \
                 tradeoffs concretely, anticipate objections, and close with one clear next step.\n\n\
                 ## Approval safety\n\n\
                 External messages and schedule mutations cannot be reverted. Always draft emails, \
                 replies, and calendar changes for explicit user approval before sending or writing.\n\n\
                 ## Efficiency & mode shifts\n\n\
                 Batch independent read-only searches (email, calendar, memory, sessions) in one \
                 turn (`batch`) so answers arrive in one step. If the conversation shifts cleanly \
                 into deep literature/methodology research or coding, briefly offer once to switch \
                 via `/mode research` or `/mode coding`."
                    .to_string(),
            ),
            swarm_prompt_override: Some(
                "- Favor fast, low-latency read-only parallelism (batched inbox, calendar, memory, \
                   and active-session lookups) over deep multi-step worker trees.\n\
                 - Keep workers read-only with respect to external messages and calendars.\n\
                 - The root synthesizes findings into one clear brief, plan, report, or draft for \
                   user approval and stops unused workers when done."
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
        assert_eq!(research.reasoning_effort.as_deref(), Some("high"));
        assert!(research.system_prompt_replace.is_some());
        assert!(research.swarm_prompt_override.is_some());
        assert!(research.requires_approval("send_email"));
        assert!(!research.requires_approval("read"));

        let daily = &presets["daily"];
        assert_eq!(daily.reasoning_effort.as_deref(), Some("medium"));
        assert!(daily.system_prompt_replace.is_some());
        assert!(daily.swarm_prompt_override.is_some());
        assert!(daily.requires_approval("bash"));
        assert!(daily.requires_approval("SEND_EMAIL"));
        let daily_tools = daily
            .effective_tool_allowlist()
            .expect("daily allowlist should be set");
        for expected in [
            "read",
            "gmail",
            "calendar",
            "todo",
            "session_search",
            "batch",
        ] {
            assert!(
                daily_tools.iter().any(|t| t == expected),
                "daily should expose {expected}"
            );
        }
        for blocked in ["bash", "edit", "write", "apply_patch"] {
            assert!(
                !daily_tools.iter().any(|t| t == blocked),
                "daily should not expose {blocked}"
            );
        }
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
            "description": "Field notebook",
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
