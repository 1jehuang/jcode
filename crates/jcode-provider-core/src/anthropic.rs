/// Anthropic betas used on Claude subscription (OAuth) requests.
///
/// `claude-code-20250219` used to be first in this list to look like the
/// official Claude Code CLI. Live probes on 2026-11-05 showed it is not needed
/// for acceptance, billing or caching, so it was removed. `oauth-2025-04-20` is
/// required. See docs/ANTHROPIC_OAUTH_IDENTITY_PROBE_2026_11_05.md.
pub const ANTHROPIC_OAUTH_BETA_HEADERS: &str = "oauth-2025-04-20,interleaved-thinking-2025-05-14,context-management-2025-06-27,prompt-caching-scope-2026-01-05,advisor-tool-2026-03-01,advanced-tool-use-2025-11-20,effort-2025-11-24";

/// OAuth betas plus Anthropic's explicit 1M context beta.
pub const ANTHROPIC_OAUTH_BETA_HEADERS_1M: &str = "oauth-2025-04-20,interleaved-thinking-2025-05-14,context-management-2025-06-27,prompt-caching-scope-2026-01-05,advisor-tool-2026-03-01,advanced-tool-use-2025-11-20,effort-2025-11-24,context-1m-2025-08-07";

/// How a Claude model exposes its 1M-token long-context window.
///
/// These classifications were verified against the live Anthropic API on a
/// Claude subscription (raw 250K-token requests): the catalog's
/// `max_input_tokens` field is not a reliable signal because it over-advertises
/// 1M for models that are still hard-capped at 200K (e.g. `claude-sonnet-4-5`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnthropicContextMode {
    /// 1M input window available by default, no beta header or `[1m]` opt-in
    /// needed (e.g. `claude-opus-4-8`, `claude-opus-4-7`).
    Native1M,
    /// 200K by default; 1M available as an opt-in via the `context-1m` beta
    /// header (the `[1m]` suffix), which may require usage credits
    /// (e.g. `claude-opus-4-6`, `claude-sonnet-4-6`).
    OptIn1M,
    /// 200K input window, with no 1M path (e.g. `claude-opus-4-5`,
    /// `claude-sonnet-4-5`, `claude-haiku-4-5`).
    Standard,
}

impl AnthropicContextMode {
    /// The default context window (in tokens) for this mode, i.e. what a request
    /// gets without opting in to the 1M beta.
    pub fn default_context_window(self) -> usize {
        match self {
            AnthropicContextMode::Native1M => 1_000_000,
            AnthropicContextMode::OptIn1M | AnthropicContextMode::Standard => 200_000,
        }
    }

    /// The context window (in tokens) when the 1M long-context path is engaged
    /// (the `[1m]` suffix). For `Standard` models there is no 1M path, so this is
    /// the same as the default.
    pub fn long_context_window(self) -> usize {
        match self {
            AnthropicContextMode::Native1M => 1_000_000,
            // Anthropic's opt-in beta advertises a 1,048,576-token window.
            AnthropicContextMode::OptIn1M => 1_048_576,
            AnthropicContextMode::Standard => 200_000,
        }
    }

    /// Whether this model has any 1M long-context path at all (native or opt-in).
    pub fn has_1m_window(self) -> bool {
        !matches!(self, AnthropicContextMode::Standard)
    }

    /// Whether jcode should surface a distinct `[1m]` picker alias for this model.
    /// Only opt-in models benefit, native-1M models already use 1M by default so
    /// a `[1m]` alias would be a redundant duplicate.
    pub fn exposes_1m_alias(self) -> bool {
        matches!(self, AnthropicContextMode::OptIn1M)
    }
}

/// Classify how a Claude model exposes long context. Accepts both canonical
/// (`claude-opus-4-8`) and dotted (`claude-opus-4.8`) forms, with or without a
/// trailing `[1m]` suffix.
///
/// Known generations are pinned to behavior verified against the live API.
/// Unknown *future* generations are classified by parsed family/version rather
/// than a hardcoded prefix list, and default optimistically to `Native1M` from
/// version 5 on. Failing closed at 200K is the worse error: it silently
/// under-reports the context meter and shrinks compaction budgets ~5x with no
/// diagnostic (issues #450, #577, #578).
pub fn anthropic_context_mode(model: &str) -> AnthropicContextMode {
    let base = normalized_claude_caps_key(model);
    if !base.starts_with("claude") {
        return AnthropicContextMode::Standard;
    }
    let (family, version) = parse_claude_family_version(&base);
    let Some(version) = version else {
        return AnthropicContextMode::Standard;
    };

    match family {
        // Opus/Sonnet: 4.7+ and 5+ are native 1M; 4.6 opts in via the
        // context-1m beta; 4.5 and older are hard-capped at 200K.
        Some("opus") | Some("sonnet") => {
            if version >= (4, 7) {
                AnthropicContextMode::Native1M
            } else if version == (4, 6) {
                AnthropicContextMode::OptIn1M
            } else {
                AnthropicContextMode::Standard
            }
        }
        // Haiku 4.5 is 200K. Newer small models are covered by the
        // version-5 optimistic default below.
        Some("haiku") if version < (5, 0) => AnthropicContextMode::Standard,
        // Optimistic default for new generations (Fable 5, Haiku 5, future
        // families): assume native 1M from version 5 on.
        _ => {
            if version >= (5, 0) {
                AnthropicContextMode::Native1M
            } else {
                AnthropicContextMode::Standard
            }
        }
    }
}

/// Check if a model name explicitly requests 1M context via suffix
/// (for example `claude-opus-4-6[1m]`).
pub fn anthropic_is_1m_model(model: &str) -> bool {
    model.ends_with("[1m]")
}

/// Whether `model` looks like a Claude id with a parseable family/version, i.e.
/// one [`anthropic_context_mode`] can classify rather than guess about.
pub fn claude_id_has_parseable_version(model: &str) -> bool {
    let base = normalized_claude_caps_key(model);
    base.starts_with("claude") && parse_claude_family_version(&base).1.is_some()
}

/// Whether [`anthropic_context_mode`]'s answer for `model` comes from a
/// generation whose long-context behavior was verified against the live
/// Anthropic API or official model specifications, rather than the optimistic
/// default for new generations.
///
/// Callers use this to decide precedence: a verified classification beats the
/// live catalog (whose `max_input_tokens` over-advertises 1M for 200K-capped
/// models), while an unverified one should yield to catalog/config data and be
/// used only as a last resort instead of the 200K default.
pub fn anthropic_context_mode_is_verified(model: &str) -> bool {
    let base = normalized_claude_caps_key(model);
    let (family, version) = parse_claude_family_version(&base);
    let Some(version) = version else {
        return false;
    };
    match family {
        // Opus/Sonnet 3.x-4.8 and Sonnet 5 were probed with raw long-context
        // requests on a live subscription. Opus 5.5 is documented as native 1M.
        Some("opus") => version <= (4, 8) || version == (5, 5),
        Some("sonnet") => version <= (5, 0),
        Some("haiku") => version <= (4, 5),
        _ => false,
    }
}

/// Models whose adaptive thinking is mandatory. Match normalized versions, not
/// prefixes, so Opus 5 and Fable 5 keep their existing optional-thinking behavior.
/// Verified against the Opus 5.5 migration guide (2026-09-22). Fable 5.2 was
/// probed live on 2026-11-11: `thinking: {type: disabled}` is a 400.
/// Opus 5.6 advertises adaptive-only thinking and requires binding controls
/// when replaying a signed block after a changed prefix (2026-12-22).
pub fn anthropic_thinking_always_on(model: &str) -> bool {
    let base = normalized_claude_caps_key(model);
    if !base.starts_with("claude-") {
        return false;
    }
    matches!(
        parse_claude_family_version(&base),
        (Some("opus"), Some((5, 5 | 6))) | (Some("fable"), Some((5, 1 | 2)))
    )
}

/// Maximum output tokens Anthropic's synchronous Messages API accepts for a
/// model, per the published model comparison table.
///
/// This matters more than it looks. Adaptive-thinking models spend their output
/// budget on thinking *and* the visible tool call, so a budget that is too
/// small truncates mid-tool-call and silently ends an agent turn. jcode used a
/// flat 32K default for every Claude model, which cut long agentic turns on
/// models that actually allow 128K.
pub fn anthropic_max_output_tokens(model: &str) -> u32 {
    let base = anthropic_strip_1m_suffix(model.trim()).to_ascii_lowercase();

    // Opus 5, Opus 4.6-4.8, Sonnet 5, Sonnet 4.6, and Fable/Mythos 5 all
    // advertise 128K max output on the synchronous Messages API.
    const LARGE_OUTPUT_PREFIXES: &[&str] = &[
        "claude-opus-5",
        "claude-opus-4-8",
        "claude-opus-4.8",
        "claude-opus-4-7",
        "claude-opus-4.7",
        "claude-opus-4-6",
        "claude-opus-4.6",
        "claude-sonnet-5",
        "claude-haiku-5",
        "claude-sonnet-4-6",
        "claude-sonnet-4.6",
        "claude-fable-5-1",
        "claude-fable-5",
        "claude-fable",
        "claude-mythos",
    ];
    if LARGE_OUTPUT_PREFIXES
        .iter()
        .any(|prefix| base.starts_with(prefix))
    {
        return 128_000;
    }

    // Haiku 4.5 tops out at 64K.
    if base.starts_with("claude-haiku-4-5") || base.starts_with("claude-haiku-4.5") {
        return 64_000;
    }

    // Older/unknown generations keep the conservative 32K jcode has always used.
    32_768
}

/// Check if a model explicitly requests 1M context via the `[1m]` suffix.
pub fn anthropic_effectively_1m(model: &str) -> bool {
    anthropic_is_1m_model(model)
}

/// Strip the `[1m]` suffix to get the actual API model name.
pub fn anthropic_strip_1m_suffix(model: &str) -> &str {
    crate::model_id::strip_long_context_suffix(model)
}

/// Get the OAuth beta header value appropriate for the model.
pub fn anthropic_oauth_beta_headers(model: &str) -> &'static str {
    if anthropic_is_1m_model(model) {
        ANTHROPIC_OAUTH_BETA_HEADERS_1M
    } else {
        ANTHROPIC_OAUTH_BETA_HEADERS
    }
}

/// How a Claude model exposes reasoning effort and thinking on the live
/// Messages API.
///
/// This is the single source of truth shared by the Anthropic runtime (request
/// building, `set_reasoning_effort` validation) and the TUI effort cycler, so
/// new models cannot drift between the two.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AnthropicReasoningCaps {
    /// Accepts `output_config: {effort}`.
    pub output_effort: bool,
    /// Accepts `thinking: {type: adaptive}`.
    pub adaptive_thinking: bool,
    /// Needs `thinking: {type: enabled, budget_tokens}` (manual budgets).
    pub manual_thinking: bool,
    /// Accepts the `xhigh` effort level.
    pub xhigh_effort: bool,
    /// Accepts the `max` effort level.
    pub max_effort: bool,
}

impl AnthropicReasoningCaps {
    /// Full modern ladder: `output_config` effort low..xhigh/max + adaptive thinking.
    const FULL: Self = Self {
        output_effort: true,
        adaptive_thinking: true,
        manual_thinking: false,
        xhigh_effort: true,
        max_effort: true,
    };
    /// `output_config` effort + adaptive thinking, but no `xhigh` level.
    const EFFORT_NO_XHIGH: Self = Self {
        output_effort: true,
        adaptive_thinking: true,
        manual_thinking: false,
        xhigh_effort: false,
        max_effort: true,
    };
    /// `output_config` effort with manual thinking budgets (Opus 4.5).
    const MANUAL_WITH_EFFORT: Self = Self {
        output_effort: true,
        adaptive_thinking: false,
        manual_thinking: true,
        xhigh_effort: false,
        max_effort: false,
    };
    /// Manual thinking budgets only (Claude 3.7 Sonnet).
    const MANUAL_ONLY: Self = Self {
        output_effort: false,
        adaptive_thinking: false,
        manual_thinking: true,
        xhigh_effort: false,
        max_effort: false,
    };
    const NONE: Self = Self {
        output_effort: false,
        adaptive_thinking: false,
        manual_thinking: false,
        xhigh_effort: false,
        max_effort: false,
    };

    /// Whether any reasoning-effort control is available at all.
    pub fn supports_reasoning_effort(self) -> bool {
        self.output_effort || self.manual_thinking
    }
}

/// Normalize a Claude id for capability matching: lowercase, `[1m]` and
/// `-YYYYMMDD` date suffixes stripped, dotted versions (`4.6`) dashed (`4-6`).
fn normalized_claude_caps_key(model: &str) -> String {
    let base = anthropic_strip_1m_suffix(model.trim())
        .to_ascii_lowercase()
        .replace('.', "-");
    crate::model_id::strip_date_suffix(&base).to_string()
}

/// Parse `(family, version)` from a normalized Claude id. Handles both
/// version-last (`claude-sonnet-4-6`) and version-first (`claude-3-7-sonnet`)
/// forms. A single version number means `.0` (`claude-sonnet-5` -> 5.0).
fn parse_claude_family_version(base: &str) -> (Option<&str>, Option<(u32, u32)>) {
    let mut family = None;
    let mut nums: Vec<u32> = Vec::new();
    for segment in base.split('-') {
        if segment == "claude" {
            continue;
        }
        if let Ok(num) = segment.parse::<u32>() {
            if nums.len() < 2 {
                nums.push(num);
            }
        } else if family.is_none() && segment.chars().all(|c| c.is_ascii_alphabetic()) {
            family = Some(segment);
        }
    }
    let version = match nums.as_slice() {
        [] => None,
        [major] => Some((*major, 0)),
        [major, minor, ..] => Some((*major, *minor)),
    };
    (family, version)
}

/// Reasoning-effort capabilities for a Claude model.
///
/// Known generations are pinned to what the live API accepts (verified live
/// 2026-07-01 for Fable 5 / Opus 4.x, 2026-07-07 for Sonnet 5). Unknown
/// *future* generations (version 5+ in any family) optimistically default to
/// the full ladder: the Anthropic runtime self-heals by stripping the
/// reasoning fields and retrying if a model rejects them, so optimism degrades
/// gracefully while pessimism silently disables effort until someone probes
/// the model and updates a table.
pub fn anthropic_reasoning_caps(model: &str) -> AnthropicReasoningCaps {
    let base = normalized_claude_caps_key(model);
    if !base.starts_with("claude") {
        return AnthropicReasoningCaps::NONE;
    }
    if base.contains("mythos") {
        return AnthropicReasoningCaps::EFFORT_NO_XHIGH;
    }
    let (family, version) = parse_claude_family_version(&base);
    let Some(version) = version else {
        return AnthropicReasoningCaps::NONE;
    };
    match family {
        Some("opus") => {
            if version >= (4, 7) {
                AnthropicReasoningCaps::FULL
            } else if version == (4, 6) {
                AnthropicReasoningCaps::EFFORT_NO_XHIGH
            } else if version == (4, 5) {
                AnthropicReasoningCaps::MANUAL_WITH_EFFORT
            } else {
                AnthropicReasoningCaps::NONE
            }
        }
        Some("sonnet") => {
            if version >= (5, 0) {
                AnthropicReasoningCaps::FULL
            } else if version == (4, 6) {
                AnthropicReasoningCaps::EFFORT_NO_XHIGH
            } else if version == (3, 7) {
                AnthropicReasoningCaps::MANUAL_ONLY
            } else {
                AnthropicReasoningCaps::NONE
            }
        }
        // Optimistic default for new generations (Fable 5, Haiku 5, future
        // families): assume the modern full ladder from version 5 on.
        _ => {
            if version >= (5, 0) {
                AnthropicReasoningCaps::FULL
            } else {
                AnthropicReasoningCaps::NONE
            }
        }
    }
}

/// Tool name sent to Anthropic on the OAuth path.
///
/// Jcode used to rename its tools to Claude Code's PascalCase names (`bash` to
/// `Bash`, `subagent` to `Agent`, ...) on the way out. Live probes on
/// 2026-11-05 showed OAuth requests with Jcode's own tool names are accepted,
/// so tools now go out under their real names. Kept as a function so call
/// sites don't churn. [`anthropic_map_tool_name_from_oauth`] still accepts the
/// old PascalCase names, so a model that emits them out of habit, or a resumed
/// transcript that contains them, still resolves.
pub fn anthropic_map_tool_name_for_oauth(name: &str) -> String {
    name.to_string()
}

/// Map a tool name returned by Anthropic back to Jcode's local name. Accepts
/// the legacy Claude Code PascalCase names for compatibility.
pub fn anthropic_map_tool_name_from_oauth(name: &str) -> String {
    match name {
        "Bash" => "bash",
        "Read" => "read",
        "Write" => "write",
        "Edit" => "edit",
        "Glob" => "glob",
        "Grep" => "grep",
        "Agent" => "subagent",
        "ScheduleWakeup" => "schedule",
        "Skill" => "skill_manage",
        _ => name,
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ALL_CLAUDE_MODELS;

    #[test]
    fn opus_55_documented_capabilities() {
        for model in [
            "claude-opus-5-5",
            "claude-opus-5.5",
            "CLAUDE-OPUS-5-5-20260922[1m]",
        ] {
            assert!(anthropic_thinking_always_on(model), "{model}");
            assert_eq!(
                anthropic_context_mode(model),
                AnthropicContextMode::Native1M
            );
            assert!(anthropic_context_mode_is_verified(model));
            assert_eq!(anthropic_max_output_tokens(model), 128_000);
            let caps = anthropic_reasoning_caps(model);
            assert!(
                caps.adaptive_thinking
                    && caps.output_effort
                    && caps.xhigh_effort
                    && caps.max_effort
            );
            assert!(!caps.manual_thinking);
        }
    }

    #[test]
    fn mandatory_thinking_matches_exact_normalized_versions() {
        for model in [
            "claude-opus-5-6",
            "claude-opus-5.6",
            "CLAUDE-OPUS-5-6-20261222[1m]",
            "claude-fable-5-1",
            "claude-fable-5.1-20260828",
            "claude-fable-5-2",
            "claude-fable-5.2",
        ] {
            assert!(anthropic_thinking_always_on(model), "{model}");
        }
        for model in [
            "claude-opus-5",
            "claude-fable-5",
            "claude-opus-4-8",
            "claude-opus-5-50",
            "claude-opus-5-60",
            "other-opus-5-5",
        ] {
            assert!(!anthropic_thinking_always_on(model), "{model}");
        }
    }

    #[test]
    fn model_suffix_helpers_require_explicit_1m_suffix() {
        assert!(!anthropic_effectively_1m("claude-opus-4-6"));
        assert!(anthropic_effectively_1m("claude-opus-4-6[1m]"));
        assert_eq!(
            anthropic_strip_1m_suffix("claude-opus-4-6[1m]"),
            "claude-opus-4-6"
        );
    }

    #[test]
    fn oauth_beta_headers_follow_1m_suffix() {
        assert_eq!(
            anthropic_oauth_beta_headers("claude-opus-4-6"),
            ANTHROPIC_OAUTH_BETA_HEADERS
        );
        assert_eq!(
            anthropic_oauth_beta_headers("claude-opus-4-6[1m]"),
            ANTHROPIC_OAUTH_BETA_HEADERS_1M
        );
    }

    #[test]
    fn oauth_tool_names_go_out_unchanged_and_legacy_names_map_back() {
        for (local, legacy) in [
            ("bash", "Bash"),
            ("read", "Read"),
            ("subagent", "Agent"),
            ("schedule", "ScheduleWakeup"),
            ("skill_manage", "Skill"),
        ] {
            assert_eq!(anthropic_map_tool_name_for_oauth(local), local);
            assert_eq!(anthropic_map_tool_name_from_oauth(legacy), local);
            assert_eq!(anthropic_map_tool_name_from_oauth(local), local);
        }
        assert_eq!(anthropic_map_tool_name_for_oauth("custom"), "custom");
    }

    #[test]
    fn oauth_betas_do_not_claim_claude_code() {
        assert!(ANTHROPIC_OAUTH_BETA_HEADERS.contains("oauth-2025-04-20"));
        assert!(!ANTHROPIC_OAUTH_BETA_HEADERS.contains("claude-code-"));
        assert!(!ANTHROPIC_OAUTH_BETA_HEADERS_1M.contains("claude-code-"));
    }

    #[test]
    fn reasoning_caps_match_live_verified_generations() {
        // Full ladder: Fable 5 (live 2026-07-01), Sonnet 5 (live 2026-07-07),
        // Opus 5 (live 2026-07-24), Opus 4.7/4.8.
        for model in [
            "claude-fable-5-1",
            "claude-fable-5",
            "claude-sonnet-5",
            "claude-opus-5",
            "claude-opus-4-8",
            "claude-opus-4-7",
        ] {
            let caps = anthropic_reasoning_caps(model);
            assert!(caps.output_effort, "{model} should support output effort");
            assert!(caps.adaptive_thinking, "{model} should be adaptive");
            assert!(caps.xhigh_effort, "{model} should support xhigh");
            assert!(caps.max_effort, "{model} should support max");
            assert!(!caps.manual_thinking);
        }

        // Effort without xhigh: Opus/Sonnet 4.6, Mythos.
        for model in ["claude-opus-4-6", "claude-sonnet-4-6", "claude-mythos"] {
            let caps = anthropic_reasoning_caps(model);
            assert!(caps.output_effort, "{model} should support output effort");
            assert!(caps.adaptive_thinking);
            assert!(!caps.xhigh_effort, "{model} has no xhigh");
            assert!(caps.max_effort, "{model} still supports max");
        }

        // Manual thinking generations.
        let opus_4_5 = anthropic_reasoning_caps("claude-opus-4-5");
        assert!(opus_4_5.output_effort && opus_4_5.manual_thinking);
        assert!(!opus_4_5.adaptive_thinking && !opus_4_5.xhigh_effort && !opus_4_5.max_effort);
        let sonnet_3_7 = anthropic_reasoning_caps("claude-3-7-sonnet");
        assert!(sonnet_3_7.manual_thinking && !sonnet_3_7.output_effort);
        assert_eq!(
            anthropic_reasoning_caps("claude-sonnet-3-7"),
            sonnet_3_7,
            "version-first and version-last forms must match"
        );

        // No reasoning-effort support.
        for model in [
            "claude-sonnet-4-5",
            "claude-haiku-4-5",
            "claude-opus-4-1",
            "claude-3-5-haiku",
            "gpt-5.5",
        ] {
            assert!(
                !anthropic_reasoning_caps(model).supports_reasoning_effort(),
                "{model} should not support effort"
            );
        }
    }

    #[test]
    fn max_output_tokens_match_published_model_limits() {
        // 128K-output generations, including dotted and [1m]/dated aliases.
        for model in [
            "claude-opus-5",
            "claude-opus-4-8",
            "claude-opus-4.8",
            "claude-opus-4-7",
            "claude-opus-4-6[1m]",
            "claude-sonnet-5",
            "claude-sonnet-4-6",
            "claude-fable-5",
            "Claude-Opus-5-20260724",
        ] {
            assert_eq!(
                anthropic_max_output_tokens(model),
                128_000,
                "{model} should allow 128K output"
            );
        }

        // Haiku 4.5 is a 64K-output model.
        assert_eq!(anthropic_max_output_tokens("claude-haiku-4-5"), 64_000);
        assert_eq!(
            anthropic_max_output_tokens("claude-haiku-4-5-20251001"),
            64_000
        );

        // Older generations keep the conservative legacy budget.
        for model in [
            "claude-opus-4-5",
            "claude-sonnet-4-5",
            "claude-sonnet-4-20250514",
            "claude-instant",
        ] {
            assert_eq!(
                anthropic_max_output_tokens(model),
                32_768,
                "{model} should keep the conservative default"
            );
        }
    }

    #[test]
    fn max_output_tokens_never_undercut_the_legacy_default() {
        // Regression guard: a per-model budget must never be *smaller* than the
        // flat 32K default jcode shipped before, or turns that used to fit would
        // start truncating.
        for model in ALL_CLAUDE_MODELS {
            assert!(
                anthropic_max_output_tokens(model) >= 32_768,
                "{model} regressed below the legacy 32K output budget"
            );
        }
    }

    #[test]
    fn reasoning_caps_normalize_suffixes_and_dots() {
        let base = anthropic_reasoning_caps("claude-sonnet-5");
        assert_eq!(anthropic_reasoning_caps("claude-sonnet-5[1m]"), base);
        assert_eq!(anthropic_reasoning_caps("claude-sonnet-5-20260701"), base);
        assert_eq!(anthropic_reasoning_caps("Claude-Sonnet-5"), base);
        assert_eq!(
            anthropic_reasoning_caps("claude-opus-4.6"),
            anthropic_reasoning_caps("claude-opus-4-6")
        );
    }

    #[test]
    fn reasoning_caps_are_optimistic_for_future_generations() {
        // New 5.x+ models default to the full ladder (the runtime self-heals
        // on 400 by stripping reasoning fields), instead of silently
        // disabling effort until someone probes them.
        for model in [
            "claude-sonnet-5-1",
            "claude-sonnet-6",
            "claude-opus-5",
            "claude-haiku-5",
            "claude-fable-6",
            "claude-nova-5",
        ] {
            let caps = anthropic_reasoning_caps(model);
            assert_eq!(
                caps,
                anthropic_reasoning_caps("claude-fable-5"),
                "{model} should default to the full modern ladder"
            );
        }
        // But old/unversioned ids stay conservative.
        assert!(!anthropic_reasoning_caps("claude-haiku-4-5").supports_reasoning_effort());
        assert!(!anthropic_reasoning_caps("claude-instant").supports_reasoning_effort());
    }
}
