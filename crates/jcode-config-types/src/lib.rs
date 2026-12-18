#![deny(unsafe_code)]
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const MIN_AUTO_RETRY_BASE_DELAY_SECS: u64 = 1;
pub const MAX_AUTO_RETRY_BACKOFF_SECS: u64 = 300;

pub fn clamp_auto_retry_base_delay_secs(value: u64) -> u64 {
    value.max(MIN_AUTO_RETRY_BASE_DELAY_SECS)
}

fn default_auto_retry_base_delay_secs() -> u64 {
    2
}

fn deserialize_auto_retry_base_delay_secs<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = u64::deserialize(deserializer)?;
    Ok(clamp_auto_retry_base_delay_secs(value))
}

fn deserialize_optional_auto_retry_base_delay_secs<'de, D>(
    deserializer: D,
) -> Result<Option<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<u64>::deserialize(deserializer)?;
    Ok(value.map(clamp_auto_retry_base_delay_secs))
}

mod display;
mod update_policy;
pub use update_policy::{CrossProviderFailoverMode, UpdateChannel};
mod menubar;
mod power;
mod session;
pub use session::{HibernationMode, SessionConfig};
mod memory_optimize;
pub use memory_optimize::MemoryOptimizeConfig;
pub use {
    display::{DisplayConfig, ResumeOpenElsewhere, ResumeTimeMode},
    menubar::MenubarConfig,
    power::PowerConfig,
};
pub mod keybindings;
mod serde_lenient;
pub use keybindings::{
    KEYBINDING_DEFAULTS, KeybindingDefault, KeybindingIssue, KeybindingIssueKind,
    KeybindingPlatform, KeybindingProvenance, PlatformDefault, default_binding, default_binding_or,
    keybinding_default, keybinding_defaults_report, validate_keybinding_defaults,
};

/// Compaction mode
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "lowercase")]
pub enum CompactionMode {
    /// Compact when context hits a fixed threshold (default)
    #[default]
    Reactive,
    /// Compact early based on predicted token growth rate
    Proactive,
    /// Compact based on semantic topic shifts and relevance scoring
    Semantic,
}

impl CompactionMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Reactive => "reactive",
            Self::Proactive => "proactive",
            Self::Semantic => "semantic",
        }
    }

    pub fn parse(input: &str) -> Option<Self> {
        match input.trim().to_ascii_lowercase().as_str() {
            "reactive" => Some(Self::Reactive),
            "proactive" => Some(Self::Proactive),
            "semantic" => Some(Self::Semantic),
            _ => None,
        }
    }
}

/// Session picker Enter action: "current-terminal" (default) or "new-terminal".
/// Ctrl+Enter performs the alternate action.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SessionPickerResumeAction {
    NewTerminal,
    #[default]
    CurrentTerminal,
}

impl SessionPickerResumeAction {
    pub fn alternate(self) -> Self {
        match self {
            Self::NewTerminal => Self::CurrentTerminal,
            Self::CurrentTerminal => Self::NewTerminal,
        }
    }
}

/// How to display file diffs from edit/write tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiffDisplayMode {
    /// Don't show diffs at all.
    Off,
    /// Show diffs inline in the chat (default).
    #[default]
    Inline,
    /// Show the full inline diff in the chat without preview truncation.
    #[serde(
        rename = "full-inline",
        alias = "full_inline",
        alias = "fullinline",
        alias = "inline-full",
        alias = "inline_full",
        alias = "inlinefull",
        alias = "full"
    )]
    FullInline,
    /// Show full file with diff highlights in side panel, synced to scroll position.
    File,
}

impl DiffDisplayMode {
    pub fn is_inline(&self) -> bool {
        matches!(self, Self::Inline | Self::FullInline)
    }

    pub fn is_full_inline(&self) -> bool {
        matches!(self, Self::FullInline)
    }

    pub fn is_file(&self) -> bool {
        matches!(self, Self::File)
    }

    pub fn has_side_pane(&self) -> bool {
        matches!(self, Self::File)
    }

    pub fn cycle(self) -> Self {
        match self {
            Self::Off => Self::Inline,
            Self::Inline => Self::FullInline,
            Self::FullInline => Self::File,
            Self::File => Self::Off,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Off => "OFF",
            Self::Inline => "Inline",
            Self::FullInline => "Inline Full",
            Self::File => "File",
        }
    }
}

#[cfg(test)]
mod diff_display_mode_tests {
    use super::DiffDisplayMode;

    #[test]
    fn diff_mode_cycle_keeps_inline_and_file_modes() {
        use DiffDisplayMode::*;
        let mut mode = Off;
        for expected in [Inline, FullInline, File, Off, Inline] {
            mode = mode.cycle();
            assert_eq!(mode, expected);
        }
        for mode in [Off, Inline, FullInline, File] {
            assert_eq!(mode.has_side_pane(), mode == File);
            assert_eq!(mode.is_inline(), matches!(mode, Inline | FullInline));
            assert_eq!(mode.is_full_inline(), mode == FullInline);
            assert_eq!(mode.is_file(), mode == File);
        }
    }

    #[test]
    fn diff_mode_remaining_values_round_trip() {
        for mode in [
            DiffDisplayMode::Off,
            DiffDisplayMode::Inline,
            DiffDisplayMode::FullInline,
            DiffDisplayMode::File,
        ] {
            let encoded = serde_json::to_string(&mode).unwrap();
            assert_eq!(
                serde_json::from_str::<DiffDisplayMode>(&encoded).unwrap(),
                mode
            );
        }
    }
}

/// How to display mermaid diagrams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiagramDisplayMode {
    /// Don't show diagrams in dedicated widgets (only inline in messages).
    ///
    /// `inline`/`off` are accepted spellings: diagrams still render inline in
    /// the transcript in this mode, and users reasonably write `"inline"`
    /// (issue #689).
    #[default]
    #[serde(alias = "inline", alias = "off")]
    None,
    /// Show diagrams in info widget margins (opportunistic, if space available).
    Margin,
    /// Show diagrams in a dedicated pinned pane (forces space allocation).
    Pinned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiagramPanePosition {
    #[default]
    Side,
    Top,
}

/// How much vertical spacing to use when rendering markdown blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MarkdownSpacingMode {
    /// Compact chat/TUI-oriented spacing.
    #[default]
    Compact,
    /// Document-style spacing between top-level blocks.
    Document,
}

/// How LaTeX math is rendered in terminal markdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LatexRenderingMode {
    /// Preserve the original LaTeX source and delimiters.
    None,
    /// Convert supported notation to terminal-friendly Unicode text.
    Unicode,
    /// Typeset formulas to PNG and display them with the terminal image protocol.
    #[default]
    Image,
}

impl LatexRenderingMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Unicode => "unicode",
            Self::Image => "image",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "none" | "raw" | "off" => Some(Self::None),
            "unicode" | "terminal" | "text" => Some(Self::Unicode),
            "image" | "images" | "png" => Some(Self::Image),
            _ => None,
        }
    }
}

impl MarkdownSpacingMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Compact => "Compact",
            Self::Document => "Document",
        }
    }
}

/// How to display the model's reasoning/thinking content in the TUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningDisplayMode {
    /// Never display reasoning content.
    #[default]
    Off,
    /// Keep every reasoning trace in the transcript (classic behavior).
    Full,
    /// Show only the *current* reasoning live; collapse it once the model
    /// commits an assistant message or tool call, then show the next one.
    Current,
}

impl ReasoningDisplayMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Full => "Full",
            Self::Current => "Current",
        }
    }

    pub fn cycle(self) -> Self {
        match self {
            Self::Off => Self::Current,
            Self::Current => Self::Full,
            Self::Full => Self::Off,
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_lowercase().as_str() {
            "off" | "none" | "false" | "0" | "no" => Some(Self::Off),
            "full" | "all" | "true" | "1" | "yes" | "on" => Some(Self::Full),
            "current" | "live" | "ephemeral" | "collapse" => Some(Self::Current),
            _ => None,
        }
    }
}

/// Compaction configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CompactionConfig {
    /// Compaction mode: reactive (default), proactive, or semantic
    pub mode: CompactionMode,

    /// [reactive] Context fraction that starts background compaction.
    pub reactive_threshold: f32,

    /// [reactive] Alternative token threshold, whichever is reached first.
    /// Zero disables the token alternative.
    pub reactive_threshold_tokens: usize,

    /// [proactive] Number of turns to look ahead when projecting token growth
    pub lookahead_turns: usize,

    /// [proactive] EWMA alpha for token growth smoothing (0.0-1.0, higher = more recency bias)
    pub ewma_alpha: f32,

    /// [proactive/semantic] Minimum context fill level (0.0-1.0), alternatively
    /// satisfied by proactive_floor_tokens when that alternative is enabled.
    pub proactive_floor: f32,

    /// [proactive/semantic] Alternative minimum token count. Either this count
    /// or proactive_floor must be reached. Zero disables the token alternative.
    pub proactive_floor_tokens: usize,

    /// [proactive/semantic] Minimum number of token snapshots needed before proactive check
    pub min_samples: usize,

    /// [proactive/semantic] Number of stable turns (no growth) before suppressing proactive compact
    pub stall_window: usize,

    /// [proactive/semantic] Minimum turns between two compactions (cooldown)
    pub min_turns_between_compactions: usize,

    /// [semantic] Cosine similarity threshold below which a topic shift is detected (0.0-1.0)
    pub topic_shift_threshold: f32,

    /// [semantic] Cosine similarity above which a message is kept verbatim (0.0-1.0)
    pub relevance_keep_threshold: f32,

    /// [semantic] Number of recent turns to look at for building the "current goal" embedding
    pub goal_window_turns: usize,

    /// Hard cap on the token budget compaction measures against, regardless of
    /// the model's advertised context window. 0 = no cap (use the model window).
    ///
    /// Every turn re-sends the whole transcript, so on a 1M-window model the
    /// default 80%-of-window trigger lets a session reach ~800k tokens per
    /// request before anything folds. Set this to e.g. 200000 to compact earlier
    /// on large-window providers. This bounds the compaction trigger budget,
    /// not the final request size when recent messages cannot be compacted.
    pub max_context_tokens: usize,

    /// Per-provider threshold overrides keyed by provider name (case-insensitive,
    /// e.g. `gemini`, `claude`, `openai`, `copilot`, `openrouter`, `bedrock`, `cursor`).
    /// Unset fields inside a provider override inherit from the top-level `[compaction]` table.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub providers: BTreeMap<String, ProviderCompactionConfig>,
}

/// Per-provider compaction threshold overrides under `[compaction.providers.<name>]`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ProviderCompactionConfig {
    /// Override `[compaction] reactive_threshold` for this provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reactive_threshold: Option<f32>,

    /// Override `[compaction] reactive_threshold_tokens` for this provider.
    /// Zero disables the absolute token threshold for this provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reactive_threshold_tokens: Option<usize>,

    /// Override `[compaction] proactive_floor` for this provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proactive_floor: Option<f32>,

    /// Override `[compaction] proactive_floor_tokens` for this provider.
    /// Zero disables the absolute token floor for this provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proactive_floor_tokens: Option<usize>,

    /// Override `[compaction] max_context_tokens` for this provider.
    /// Zero disables the cap for this provider.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_context_tokens: Option<usize>,
}

impl CompactionConfig {
    /// Look up a per-provider override by provider name (case-insensitive).
    pub fn provider_override(&self, provider: &str) -> Option<&ProviderCompactionConfig> {
        let needle = provider.trim();
        if needle.is_empty() {
            return None;
        }
        self.providers
            .iter()
            .find(|(key, _)| key.trim().eq_ignore_ascii_case(needle))
            .map(|(_, value)| value)
    }

    pub fn effective_reactive_threshold(&self, provider: Option<&str>) -> f32 {
        provider
            .and_then(|p| self.provider_override(p))
            .and_then(|o| o.reactive_threshold)
            .unwrap_or(self.reactive_threshold)
    }

    pub fn effective_reactive_threshold_tokens(&self, provider: Option<&str>) -> usize {
        provider
            .and_then(|p| self.provider_override(p))
            .and_then(|o| o.reactive_threshold_tokens)
            .unwrap_or(self.reactive_threshold_tokens)
    }

    pub fn effective_proactive_floor(&self, provider: Option<&str>) -> f32 {
        provider
            .and_then(|p| self.provider_override(p))
            .and_then(|o| o.proactive_floor)
            .unwrap_or(self.proactive_floor)
    }

    pub fn effective_proactive_floor_tokens(&self, provider: Option<&str>) -> usize {
        provider
            .and_then(|p| self.provider_override(p))
            .and_then(|o| o.proactive_floor_tokens)
            .unwrap_or(self.proactive_floor_tokens)
    }

    pub fn effective_max_context_tokens(&self, provider: Option<&str>) -> usize {
        provider
            .and_then(|p| self.provider_override(p))
            .and_then(|o| o.max_context_tokens)
            .unwrap_or(self.max_context_tokens)
    }
}

impl Default for CompactionConfig {
    fn default() -> Self {
        Self {
            mode: CompactionMode::Reactive,
            reactive_threshold: 0.80,
            reactive_threshold_tokens: 400_000,
            lookahead_turns: 15,
            ewma_alpha: 0.3,
            proactive_floor: 0.40,
            proactive_floor_tokens: 150_000,
            min_samples: 3,
            stall_window: 5,
            min_turns_between_compactions: 10,
            topic_shift_threshold: 0.45,
            relevance_keep_threshold: 0.65,
            goal_window_turns: 5,
            max_context_tokens: 0,
            providers: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum NamedProviderType {
    #[serde(alias = "openai-compatible", alias = "openai_compatible")]
    #[default]
    OpenAiCompatible,
    #[serde(alias = "anthropic-compatible", alias = "anthropic_compatible")]
    AnthropicCompatible,
    OpenRouter,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum NamedProviderAuth {
    #[serde(alias = "Bearer", alias = "BEARER")]
    #[default]
    Bearer,
    #[serde(alias = "Header", alias = "HEADER")]
    Header,
    #[serde(alias = "None", alias = "NONE")]
    None,
}

/// Per-model cost configuration for custom OpenAI-compatible providers.
/// Prices are in USD per million tokens, matching the opencode `cost` object.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct ModelCostConfig {
    /// USD per million input tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<f64>,
    /// USD per million output tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<f64>,
    /// USD per million cache-read tokens.
    #[serde(default, alias = "cache-read", skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<f64>,
    /// USD per million cache-write tokens.
    #[serde(
        default,
        alias = "cache-write",
        skip_serializing_if = "Option::is_none"
    )]
    pub cache_write: Option<f64>,
}

/// One rung of a per-model reasoning-effort map. A rung either forwards a
/// concrete wire value (`reasoning_effort = "..."`) or is disabled so the
/// effort picker hides it and `/effort` rejects it, mirroring opencode's
/// per-effort `{ reasoningEffort }` / `{ disabled }` shapes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ReasoningEffortRungConfig {
    /// Wire value sent as the OpenAI-compatible `reasoning_effort` request
    /// field when this rung is selected. When omitted, the rung's key is sent
    /// as-is (identity mapping).
    #[serde(
        rename = "reasoningEffort",
        alias = "reasoning_effort",
        skip_serializing_if = "Option::is_none"
    )]
    pub reasoning_effort: Option<String>,
    /// Hide this rung from the effort picker and reject selecting it via
    /// `/effort`, opencode-style.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
}

/// User-facing effort rungs that a reasoning map may configure. The keys are
/// the ladder shown in `/effort`; wire values can be any string the endpoint
/// accepts.
pub const REASONING_EFFORT_MAP_KEYS: &[&str] =
    &["none", "minimal", "low", "medium", "high", "xhigh", "max"];

/// Per-model reasoning-effort map for custom OpenAI-compatible providers.
/// Mirrors opencode's per-model reasoning effort mapping: each user-facing
/// effort rung (`none`, `low`, `high`, `xhigh`, ...) can be mapped to the
/// concrete wire value the endpoint expects, or disabled entirely.
///
/// Example (`config.toml`):
/// ```toml
/// [[providers.gateway.models]]
/// id = "my-model"
/// reasoning = true
/// [providers.gateway.models.reasoning_map]
/// xhigh = { reasoningEffort = "xhigh" }
/// high   = { reasoningEffort = "high" }
/// none   = { reasoningEffort = "none" }
/// medium = { disabled = true }
/// low    = { disabled = true }
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ReasoningEffortMapConfig {
    pub none: Option<ReasoningEffortRungConfig>,
    pub minimal: Option<ReasoningEffortRungConfig>,
    pub low: Option<ReasoningEffortRungConfig>,
    pub medium: Option<ReasoningEffortRungConfig>,
    pub high: Option<ReasoningEffortRungConfig>,
    pub xhigh: Option<ReasoningEffortRungConfig>,
    pub max: Option<ReasoningEffortRungConfig>,
}

impl ReasoningEffortMapConfig {
    /// Configured rungs in ladder order.
    pub fn rungs(&self) -> impl Iterator<Item = (&'static str, &ReasoningEffortRungConfig)> {
        let candidates: [(&'static str, &Option<ReasoningEffortRungConfig>); 7] = [
            ("none", &self.none),
            ("minimal", &self.minimal),
            ("low", &self.low),
            ("medium", &self.medium),
            ("high", &self.high),
            ("xhigh", &self.xhigh),
            ("max", &self.max),
        ];
        candidates
            .into_iter()
            .filter_map(|(key, rung)| rung.as_ref().map(|rung| (key, rung)))
    }

    /// The configured rung entry for a user-facing rung key, if listed.
    pub fn rung(&self, rung: &str) -> Option<&ReasoningEffortRungConfig> {
        match rung {
            "none" => self.none.as_ref(),
            "minimal" => self.minimal.as_ref(),
            "low" => self.low.as_ref(),
            "medium" => self.medium.as_ref(),
            "high" => self.high.as_ref(),
            "xhigh" => self.xhigh.as_ref(),
            "max" => self.max.as_ref(),
            _ => None,
        }
    }

    /// True when the rung is explicitly configured as disabled.
    pub fn is_disabled(&self, rung: &str) -> bool {
        self.rung(rung).is_some_and(|config| config.disabled)
    }

    /// True when no rung is configured.
    pub fn is_empty(&self) -> bool {
        self.none.is_none()
            && self.minimal.is_none()
            && self.low.is_none()
            && self.medium.is_none()
            && self.high.is_none()
            && self.xhigh.is_none()
            && self.max.is_none()
    }

    /// Resolve a user-facing rung to its wire value, or `None` when the rung
    /// is disabled or not listed in the map (callers decide the fallback for
    /// unlisted rungs; the default is identity mapping).
    pub fn resolve(&self, rung: &str) -> Option<String> {
        let rung_config = self.rung(rung)?;
        if rung_config.disabled {
            return None;
        }
        Some(
            rung_config
                .reasoning_effort
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or(rung)
                .to_string(),
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct NamedProviderModelConfig {
    pub id: String,
    /// Explicitly enable or disable `/effort` for this model. When omitted,
    /// the provider-level setting and built-in model-family detection apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<bool>,
    /// Reasoning effort selected when this model becomes active. This overrides
    /// `[provider].openai_reasoning_effort` for this model only.
    #[serde(
        default,
        alias = "reasoning-effort",
        skip_serializing_if = "Option::is_none"
    )]
    pub reasoning_effort: Option<String>,
    /// Short model label shown in the picker. Requests still use `id`; `name`,
    /// `display-name`, and `label` are accepted as configuration aliases.
    #[serde(
        default,
        alias = "name",
        alias = "display-name",
        alias = "label",
        skip_serializing_if = "Option::is_none"
    )]
    pub display_name: Option<String>,
    /// Programmatic compatibility field for callers constructing this config.
    /// TOML `name` values are deserialized into `display_name` instead.
    #[serde(skip)]
    pub name: Option<String>,
    #[serde(
        default,
        alias = "context_limit",
        alias = "context-length",
        alias = "context-window",
        alias = "context_length",
        skip_serializing_if = "Option::is_none"
    )]
    pub context_window: Option<usize>,
    /// Maximum output tokens the model can generate. Mirrors opencode's
    /// `limit.output`. When unset, jcode uses its default max-tokens behavior.
    #[serde(
        default,
        alias = "output_limit",
        alias = "max_output_tokens",
        alias = "max-output-tokens",
        alias = "max_tokens",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_output_tokens: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub input: Vec<String>,
    /// Per-model pricing in USD per million tokens. Overrides models.dev catalog
    /// pricing for custom/gateway models. Mirrors opencode's per-model `cost`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<ModelCostConfig>,
    /// Per-model reasoning-effort mapping (opencode parity). Keys are the
    /// user-facing effort rungs; values map them to concrete wire values or
    /// disable them.
    #[serde(
        default,
        alias = "reasoning-map",
        skip_serializing_if = "Option::is_none"
    )]
    pub reasoning_map: Option<ReasoningEffortMapConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct NamedProviderConfig {
    #[serde(rename = "type")]
    pub provider_type: NamedProviderType,
    /// Human-friendly display name shown in the `/model` picker for this
    /// provider profile. When unset, the profile key (the `[providers.<key>]`
    /// section name) is used. Mirrors opencode's provider-level `name` field.
    #[serde(default, alias = "name", skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub base_url: String,
    pub api: Option<String>,
    pub auth: NamedProviderAuth,
    pub auth_header: Option<String>,
    /// Extra HTTP headers sent with every request to this provider.
    /// Applied after jcode's own headers, overriding any same-named header.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub headers: std::collections::BTreeMap<String, String>,
    /// Header names mapped to candidate values; one candidate is picked at
    /// random per outgoing request, overriding any same-named `headers` entry.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub random_headers: std::collections::BTreeMap<String, Vec<String>>,
    /// Header names mapped to UTF-8 files with one candidate per nonblank line.
    /// Relative paths resolve from the config directory.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub random_header_files: std::collections::BTreeMap<String, String>,
    /// Rotate the random-header identity every N requests: 0 = disabled
    /// when explicitly set, 1 = new pick per request, N = keep the pick for N
    /// requests. An omitted profile value inherits the global setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub random_headers_rotation_requests: Option<u64>,
    /// Override the `User-Agent` header for requests to this provider.
    /// Takes precedence over the global `[provider].user_agent` value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
    pub api_key_env: Option<String>,
    pub api_key: Option<String>,
    pub env_file: Option<String>,
    pub default_model: Option<String>,
    pub requires_api_key: Option<bool>,
    #[serde(default)]
    pub provider_routing: bool,
    #[serde(default)]
    pub model_catalog: bool,
    #[serde(default)]
    pub allow_provider_pinning: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<NamedProviderModelConfig>,
    /// Extra top-level JSON fields merged into every chat/completions request
    /// body sent to this provider. Lets users inject non-standard parameters
    /// some OpenAI-compatible backends require (e.g. NVIDIA NIM DeepSeek-V4
    /// needs `chat_template_kwargs = { thinking = true, reasoning_effort = "high" }`).
    /// Must be a JSON object; keys here override jcode-generated body fields.
    #[serde(default, alias = "extra-body", skip_serializing_if = "Option::is_none")]
    pub extra_body: Option<serde_json::Value>,
    /// Whether this endpoint accepts the DeepSeek-style top-level
    /// `reasoning_effort` request field (`/effort` support). When unset, jcode
    /// auto-detects it from the active model id (DeepSeek-family models
    /// support it regardless of which gateway serves them). Set `false` to
    /// suppress auto-detection for strict-schema endpoints.
    #[serde(
        default,
        alias = "supports-reasoning-effort",
        alias = "reasoning_effort",
        skip_serializing_if = "Option::is_none"
    )]
    pub supports_reasoning_effort: Option<bool>,
    /// Disable model-name based reasoning detection for this profile. Explicit
    /// provider/model capability settings continue to work.
    #[serde(default, alias = "disable-reasoning-heuristics")]
    pub disable_reasoning_heuristics: bool,
    /// Per-provider override for `[provider] auto_retry_base_delay_secs`.
    /// When unset, the global value is used. Lets you be gentler on a shared
    /// gateway that returns 429 without retry-after.
    #[serde(
        default,
        deserialize_with = "deserialize_optional_auto_retry_base_delay_secs",
        skip_serializing_if = "Option::is_none"
    )]
    pub auto_retry_base_delay_secs: Option<u64>,
    /// Per-provider override for `[provider] auto_retry_enabled`.
    /// When unset, the global value is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_retry_enabled: Option<bool>,
    /// Per-provider override for `[provider] auto_retry_max_attempts`.
    /// When unset, the global value is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_retry_max_attempts: Option<u8>,
}

impl Default for NamedProviderConfig {
    fn default() -> Self {
        Self {
            provider_type: NamedProviderType::OpenAiCompatible,
            display_name: None,
            base_url: String::new(),
            api: None,
            auth: NamedProviderAuth::Bearer,
            auth_header: None,
            headers: std::collections::BTreeMap::new(),
            random_headers: std::collections::BTreeMap::new(),
            random_header_files: std::collections::BTreeMap::new(),
            random_headers_rotation_requests: None,
            user_agent: None,
            api_key_env: None,
            api_key: None,
            env_file: None,
            default_model: None,
            requires_api_key: None,
            provider_routing: false,
            model_catalog: false,
            allow_provider_pinning: false,
            models: Vec::new(),
            extra_body: None,
            supports_reasoning_effort: None,
            disable_reasoning_heuristics: false,
            auto_retry_base_delay_secs: None,
            auto_retry_enabled: None,
            auto_retry_max_attempts: None,
        }
    }
}

/// Remembered trust decisions for external auth sources managed by other tools.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AuthConfig {
    /// External auth source ids that the user has approved jcode to read/use.
    pub trusted_external_sources: Vec<String>,
    /// Path-bound approvals for external auth sources managed by other tools.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trusted_external_source_paths: Vec<String>,
}

/// Agent-specific model defaults.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentsConfig {
    /// Optional default model override for spawned swarm/subagent sessions.
    ///
    /// Leave unset (or use `"inherit"` / `"coordinator"`) to have spawned swarm
    /// agents inherit the spawning coordinator's model. Set to a concrete model
    /// string to change the worker default.
    pub swarm_model: Option<String>,
    /// Opt in to agent-selected worker models, restricted to the exact allowlist.
    pub swarm_model_selection: bool,
    /// Exact model/route strings the agent may request. Empty denies all overrides.
    pub swarm_model_allowlist: Vec<String>,
    /// Reasoning effort for spawned swarm workers (`"low"`, `"medium"`,
    /// `"high"`, ...). The swarm tool does not let agents choose worker
    /// effort. Unset means `"low"`.
    pub swarm_effort: Option<String>,
    /// Root reasoning effort in swarm mode. Unset or invalid means `low`.
    /// This does not change worker effort (`swarm_effort`).
    pub swarm_root_effort: Option<String>,
    /// Default terminal mode for swarm-created agents.
    pub swarm_spawn_mode: SwarmSpawnMode,
    /// Jev Decisions provider for recall: auto, openrouter, typesafe, laya,
    /// aimlapi, or jcode. Auto uses a provider-specific BYOK credential before Jcode.
    #[serde(default = "default_memory_jev_provider")]
    pub memory_jev_provider: String,
    /// Optional model override for memory Jev Decisions.
    pub memory_jev_model: Option<String>,
    /// Optional model override for browser Jev Decisions.
    pub browser_jev_model: Option<String>,
    /// Optional model override for voice Jev Decisions.
    pub voice_jev_model: Option<String>,
    /// Minimum Jev relevance probability. Invalid values fail closed.
    #[serde(default = "default_memory_jev_threshold")]
    pub memory_jev_threshold: f32,
    /// Optional model override for memory extraction only, never recall.
    ///
    /// When `memory_sidecar_backend` is unset ("auto"), this is only used for
    /// OpenAI or Claude models; any other value falls back to auto-select. When
    /// `memory_sidecar_backend = "provider"`, this model is passed to the active
    /// provider via `set_model` before `complete_simple`, so the sidecar uses the
    /// model you specify instead of the provider's default.
    pub memory_model: Option<String>,
    /// Optional reasoning effort override for the memory extraction sidecar
    /// (`"none"`, `"minimal"`, `"low"`, `"medium"`, `"high"`, `"xhigh"`, ...).
    /// Effective on every backend: OpenAI effort, Claude thinking budget or
    /// `output_config` effort (model-dependent), or the live provider's effort
    /// knob. Leave unset for the per-model default.
    pub memory_effort: Option<String>,
    /// Explicit backend selection for the memory sidecar.
    ///
    /// - `"auto"` (default): auto-select OpenAI, then Claude, then the active
    ///   provider, based on which credentials exist.
    /// - `"openai"`: force the OpenAI Responses API backend (requires Codex
    ///   credentials).
    /// - `"claude"`: force the Claude Messages API backend (requires Claude
    ///   credentials).
    /// - `"provider"`: dispatch through the active agent provider via
    ///   `complete_simple`. Works with any provider (Copilot, Gemini, Cursor,
    ///   Bedrock, OpenRouter, custom OpenAI-compatible, etc.). Use this when
    ///   you want the sidecar to use your main provider's model instead of
    ///   OpenAI/Claude.
    ///
    /// Env override: `JCODE_MEMORY_SIDECAR_BACKEND`.
    #[serde(default)]
    pub memory_sidecar_backend: Option<String>,
    /// Fallback behavior when no memory model is marked (neither at session
    /// level nor in config).
    ///
    /// - `"openai_claude"` (default): try OpenAI, then Claude, then the active
    ///   provider's current model. This preserves the legacy auto-select behavior.
    /// - `"provider"`: use the active provider's current model directly, skipping
    ///   the OpenAI/Claude credential checks.
    /// - `"none"`: memory sidecar is disabled when no model is explicitly marked,
    ///   preventing unintended use of a different model for memory.
    ///
    /// Env override: `JCODE_MEMORY_SIDECAR_FALLBACK`.
    #[serde(default)]
    pub memory_sidecar_fallback: String,
    /// Whether optional automatic memory extraction may use a text-generating
    /// sidecar. Recall always uses Jev and is independent of this setting.
    #[serde(default = "default_memory_sidecar_enabled")]
    pub memory_sidecar_enabled: bool,
    /// Legacy setting, retained for config compatibility. Jev recall ignores it.
    #[serde(default = "default_memory_rerank_cadence")]
    pub memory_rerank_cadence: usize,
    /// Legacy setting, retained for config compatibility. Jev recall ignores it.
    #[serde(default = "default_memory_rerank_votes")]
    pub memory_rerank_votes: usize,
    /// Legacy setting, retained for config compatibility. Jev recall ignores it.
    #[serde(default = "default_memory_rerank_min_agree")]
    pub memory_rerank_min_agree: usize,
    /// Legacy benchmark/debug embedding backend. Jev recall never uses it.
    #[serde(default = "default_memory_embedding_backend")]
    pub memory_embedding_backend: String,
    /// OpenAI embedding model name when `memory_embedding_backend = "openai"`.
    /// Unset = `text-embedding-3-small`. Env: `JCODE_MEMORY_EMBEDDING_MODEL`.
    #[serde(default)]
    pub memory_embedding_model: Option<String>,
    /// Optional override for the embeddings API base URL (no trailing slash),
    /// for OpenAI-compatible gateways. Unset = `https://api.openai.com/v1`.
    /// Env: `JCODE_MEMORY_EMBEDDING_BASE_URL`.
    #[serde(default)]
    pub memory_embedding_base_url: Option<String>,
    /// Optional override for the remote embedding dimensionality (vector-space
    /// metadata / sanity checks). Unset = inferred from the model name.
    #[serde(default)]
    pub memory_embedding_dim: Option<usize>,
    /// Maximum number of live swarm worker agents in one swarm. This is the RAM
    /// safety budget for spawning. Completed/stopped workers do not consume
    /// slots. `0` disables this configurable guard,
    /// leaving only the absolute `MAX_SWARM_MEMBERS` hard cap.
    /// Env override: `JCODE_SWARM_MAX_CONCURRENT_AGENTS`.
    #[serde(default = "default_swarm_max_concurrent_agents")]
    pub swarm_max_concurrent_agents: usize,
    /// Stalled-worker watchdog window in seconds. A running swarm worker with
    /// no streamed tokens, tool events, or task heartbeats for this long, and
    /// no tool currently executing, is flagged as stalled in swarm status and
    /// its coordinator is notified once. `0` disables the watchdog.
    /// Env override: `JCODE_SWARM_STALL_AFTER_SECS`.
    #[serde(default = "default_swarm_stall_after_secs")]
    pub swarm_stall_after_secs: u64,
    /// When the watchdog flags a worker as stalled, also queue a short nudge
    /// message into the worker's own session. Off by default.
    /// Env override: `JCODE_SWARM_STALL_NUDGE`.
    #[serde(default)]
    pub swarm_stall_nudge: bool,
}

fn default_swarm_stall_after_secs() -> u64 {
    600
}

fn default_swarm_max_concurrent_agents() -> usize {
    32
}

fn default_memory_embedding_backend() -> String {
    "local".to_string()
}

fn default_memory_jev_provider() -> String {
    "auto".to_string()
}

fn default_memory_jev_threshold() -> f32 {
    0.8
}

fn default_memory_sidecar_enabled() -> bool {
    true
}

fn default_memory_rerank_cadence() -> usize {
    3
}

fn default_memory_rerank_votes() -> usize {
    2
}

fn default_memory_rerank_min_agree() -> usize {
    2
}

#[path = "lib_agents_defaults.rs"]
mod agents_defaults;

/// How swarm-created agents should be spawned.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum SwarmSpawnMode {
    /// Open a visible/headed terminal window. This was the historical default.
    Visible,
    /// Create the worker in-process without opening a terminal window.
    Headless,
    /// Like headless (no terminal window), but the coordinator renders a live
    /// inline gallery viewport of each worker's streaming output.
    #[default]
    Inline,
    /// Try visible first and fall back to headless if a window cannot be opened.
    Auto,
}

impl SwarmSpawnMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "visible" | "headed" => Some(Self::Visible),
            "headless" => Some(Self::Headless),
            "inline" => Some(Self::Inline),
            "auto" => Some(Self::Auto),
            _ => None,
        }
    }

    /// Canonical lowercase string for this mode (matches the config/env values).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Visible => "visible",
            Self::Headless => "headless",
            Self::Inline => "inline",
            Self::Auto => "auto",
        }
    }
}

/// Terminal window/pane spawning configuration.
///
/// Without a `spawn_hook`, Unix clients inside tmux are opened in a right-side
/// pane by the built-in launcher. `JCODE_TERMINAL` explicitly selects a terminal
/// emulator instead.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TerminalConfig {
    /// External command that takes over headed session spawns (new terminal
    /// windows for swarm agents, resume-in-new-terminal, self-dev, restarts).
    ///
    /// When set, jcode runs `<spawn_hook> <jcode-binary> <args...>` instead of
    /// opening a terminal emulator itself, with `JCODE_SPAWN_*` metadata env
    /// vars describing the spawn (kind, session id, title, cwd, full command).
    /// This lets multiplexers and wrappers (tmux, kitty remote, zellij, herd
    /// runners, window managers) decide where and how the session appears.
    ///
    /// Example: `spawn_hook = "tmux new-window"` opens each headed spawn as a
    /// tmux window in the current server. If the hook fails to launch, jcode
    /// falls back to its built-in terminal detection.
    ///
    /// Env override: `JCODE_SPAWN_HOOK` (set empty to disable a config hook).
    pub spawn_hook: Option<String>,
    /// External command used to focus/raise an existing session window.
    ///
    /// When set, jcode runs the hook (instead of wmctrl/xdotool) whenever it
    /// wants to bring a session's window to the foreground, with
    /// `JCODE_FOCUS_SESSION_ID` and `JCODE_FOCUS_TITLE` env vars. Pair this
    /// with `spawn_hook` so wrappers that own placement (tmux, kitty remote,
    /// herd) also own focus (e.g. `tmux select-window`, Wayland compositor
    /// IPC like `niri msg`).
    ///
    /// Env override: `JCODE_FOCUS_HOOK` (set empty to disable a config hook).
    pub focus_hook: Option<String>,
    /// Terminal used by the macOS Cmd+; launch hotkey and in-app session spawns.
    ///
    /// One of: `ghostty`, `iterm2`, `wezterm`, `warp`, `alacritty`, `vscode`,
    /// `terminal` (Apple Terminal). When set, this is the source of truth for
    /// which terminal jcode launches into and is preferred over the legacy
    /// `~/.jcode/preferred_terminal.json` file. Re-run `jcode setup-hotkey`
    /// after changing it so the generated launcher script picks up the change.
    ///
    /// macOS only; ignored on other platforms.
    pub preferred: Option<String>,
}

/// Lifecycle hooks: external commands jcode runs at well-defined points.
///
/// Hook commands are parsed shell-style (quotes work) but executed directly,
/// with `JCODE_HOOK_*` env vars describing the event (`JCODE_HOOK_EVENT`,
/// `JCODE_HOOK_SESSION_ID`, `JCODE_HOOK_CWD`, event-specific fields, and a
/// `JCODE_HOOK_PAYLOAD` JSON mirror). Hook processes get
/// `JCODE_HOOKS_DISABLED=1` so nested jcode invocations don't recurse.
///
/// All hooks except `pre_tool` are observers: detached, fire-and-forget,
/// failures only logged. `pre_tool` is a gate: jcode waits for it and exit
/// code 2 blocks the tool call (stderr becomes the error shown to the model);
/// exit 0 allows; anything else fails open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookCommands(Vec<String>);

impl HookCommands {
    pub fn one(command: impl Into<String>) -> Self {
        Self(vec![command.into()])
    }

    pub fn many(commands: Vec<String>) -> Self {
        Self(commands)
    }

    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(String::as_str)
    }

    pub fn first(&self) -> Option<&str> {
        self.0.first().map(String::as_str)
    }
}

impl Serialize for HookCommands {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        if let [command] = self.0.as_slice() {
            command.serialize(serializer)
        } else {
            self.0.serialize(serializer)
        }
    }
}

impl<'de> Deserialize<'de> for HookCommands {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum OneOrMany {
            One(String),
            Many(Vec<String>),
        }

        Ok(match OneOrMany::deserialize(deserializer)? {
            OneOrMany::One(command) => Self::one(command),
            OneOrMany::Many(commands) => Self::many(commands),
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct HooksConfig {
    /// Synchronous input transformers run before each tool call. Each receives
    /// the tool input JSON on stdin and may print replacement JSON on stdout.
    /// Empty stdout or any failure leaves the input unchanged.
    pub pre_tool_transform: Option<HookCommands>,
    /// Max milliseconds to wait for each input transformer (default: 500).
    pub pre_tool_transform_timeout_ms: u64,
    /// Runs when an agent turn begins (after the user message is added and
    /// before the model starts generating). Fires before the first `pre_tool`,
    /// so integrations can detect that the agent is actively working even while
    /// it is only thinking/streaming text. Fields: MODEL, SOURCE
    /// ("chat"/"resume"/"ambient"). Env override: JCODE_HOOK_TURN_START.
    pub turn_start: Option<HookCommands>,
    /// Runs when an agent turn completes.
    /// Fields: STATUS ("ok"/"error"), DURATION_MS, MODEL, LAST_ASSISTANT_TEXT.
    /// Env override: JCODE_HOOK_TURN_END.
    pub turn_end: Option<HookCommands>,
    /// Runs when a session becomes active (created or resumed).
    /// Fields: SOURCE ("create"/"resume").
    /// Env override: JCODE_HOOK_SESSION_START.
    pub session_start: Option<HookCommands>,
    /// Runs when a session closes normally.
    /// Env override: JCODE_HOOK_SESSION_END.
    pub session_end: Option<HookCommands>,
    /// Gate hook before each tool call. Receives TOOL_NAME and the tool input
    /// JSON on stdin (also truncated in TOOL_INPUT). Exit 0 allows, exit 2
    /// blocks (stderr is fed back to the model), anything else fails open.
    /// Env override: JCODE_HOOK_PRE_TOOL.
    pub pre_tool: Option<HookCommands>,
    /// Runs after each tool call completes.
    /// Fields: TOOL_NAME, TOOL_CALL_ID, TOOL_INPUT, TOUCHED_PATHS, STATUS
    /// ("ok"/"error"), DURATION_MS, OUTPUT_BYTES, ERROR.
    /// Env override: JCODE_HOOK_POST_TOOL.
    pub post_tool: Option<HookCommands>,
    /// Synchronous hook after each successful tool call. Same fields as
    /// post_tool, tool input JSON on stdin. Its stdout is appended to the tool
    /// result the model sees (e.g. linter output for edited files).
    /// Env override: JCODE_HOOK_POST_TOOL_FEEDBACK.
    pub post_tool_feedback: Option<HookCommands>,
    /// Max milliseconds to wait for each post_tool_feedback hook (default:
    /// 10000). Env override: JCODE_HOOK_POST_TOOL_FEEDBACK_TIMEOUT_MS.
    pub post_tool_feedback_timeout_ms: u64,
    /// Max milliseconds to wait for the pre_tool gate before failing open
    /// (default: 5000). Env override: JCODE_HOOK_PRE_TOOL_TIMEOUT_MS.
    pub pre_tool_timeout_ms: u64,
}

impl Default for HooksConfig {
    fn default() -> Self {
        Self {
            pre_tool_transform: None,
            pre_tool_transform_timeout_ms: 500,
            turn_start: None,
            turn_end: None,
            session_start: None,
            session_end: None,
            pre_tool: None,
            post_tool: None,
            post_tool_feedback: None,
            post_tool_feedback_timeout_ms: 10_000,
            pre_tool_timeout_ms: 5000,
        }
    }
}

/// Automatic end-of-turn code review configuration.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AutoReviewConfig {
    /// Enable autoreview by default for new/resumed sessions (default: false)
    pub enabled: bool,
    /// Optional model override for autoreview reviewer sessions.
    pub model: Option<String>,
}

/// Automatic end-of-turn execution judging configuration.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AutoJudgeConfig {
    /// Enable autojudge by default for new/resumed sessions (default: false)
    pub enabled: bool,
    /// Optional model override for autojudge sessions.
    pub model: Option<String>,
}

/// Keybinding configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct KeybindingsConfig {
    /// Scroll up key (default: "ctrl+k")
    pub scroll_up: String,
    /// Scroll down key (default: "ctrl+j")
    pub scroll_down: String,
    /// Page up key (default: "alt+u")
    pub scroll_page_up: String,
    /// Page down key (default: "alt+d")
    pub scroll_page_down: String,
    /// Model switch next key (default: "ctrl+tab")
    pub model_switch_next: String,
    /// Model switch previous key (default: "ctrl+shift+tab")
    pub model_switch_prev: String,
    /// Accept the post-error fallback offer: switch to the next best
    /// model/auth-method and resend the failed turn (default: "ctrl+y").
    pub fallback_switch: String,
    /// Effort increase key (default: "cmd+right" on macOS, "alt+right" elsewhere)
    pub effort_increase: String,
    /// Effort decrease key (default: "cmd+left" on macOS, "alt+left" elsewhere)
    pub effort_decrease: String,
    /// Speed tier increase key, Standard -> Fast -> Ultrafast (default: "alt+up")
    pub speed_increase: String,
    /// Speed tier decrease key, Ultrafast -> Fast -> Standard (default: "alt+down")
    pub speed_decrease: String,
    /// Centered mode toggle key (default: "alt+c")
    pub centered_toggle: String,
    /// Scroll to previous prompt key (default: "ctrl+[")
    pub scroll_prompt_up: String,
    /// Scroll to next prompt key (default: "ctrl+]")
    pub scroll_prompt_down: String,
    /// Scroll bookmark toggle key (default: "ctrl+g")
    pub scroll_bookmark: String,
    /// Toggle auto-poke (default: "ctrl+p"). Set "" to disable.
    pub auto_poke_toggle: String,
    /// Scroll up fallback key (default: unset; Cmd+K moves up by prompt on macOS)
    pub scroll_up_fallback: String,
    /// Scroll down fallback key (default: unset; Cmd+J moves down by prompt on macOS)
    pub scroll_down_fallback: String,
    /// Workspace navigation left key (default: "alt+h")
    pub workspace_left: String,
    /// Workspace navigation down key (default: "alt+j")
    pub workspace_down: String,
    /// Workspace navigation up key (default: "alt+k")
    pub workspace_up: String,
    /// Workspace navigation right key (default: "alt+l")
    pub workspace_right: String,
    /// Toggle the side panel (default: "alt+m")
    pub side_panel_toggle: String,
    /// Toggle copy/selection mode (default: "alt+y")
    pub copy_selection_toggle: String,
    /// Toggle the diagram pane position (default: "alt+t")
    pub diagram_pane_toggle: String,
    /// Show/hide the pinned diagram pane (default: "alt+shift+m")
    pub diagram_pane_visibility_toggle: String,
    /// Toggle typing scroll lock (default: "alt+s")
    pub typing_scroll_lock_toggle: String,
    /// Cycle inline diff display mode (default: unbound; use /diff)
    pub diff_mode_cycle: String,
    /// Show the git commit log of the current project (default: "alt+g")
    pub commit_log: String,
    /// Toggle the info widget (default: "alt+i")
    pub info_widget_toggle: String,
    /// Show/dismiss the session todo list as an inline card in the chat
    /// transcript (default: "alt+x")
    pub todo_card_toggle: String,
    /// Focus/unfocus the inline swarm panel for keyboard navigation (default:
    /// "alt+n"; alt+↑/↓ select, alt+o pops out, alt+shift+p opens the swarm
    /// prompt, esc exits). Active only when `agents.swarm_spawn_mode = "inline"`
    /// and the session manages swarm agents.
    pub swarm_panel_focus: String,
    /// Spawn a fresh jcode session in a new terminal window (default: unbound).
    /// Example: "alt+enter".
    pub new_terminal: String,
    /// Open the `/resume` session picker (default: "cmd+b" on macOS, "alt+r"
    /// elsewhere). Set "" to disable.
    pub open_resume: String,
    /// Start/stop built-in voice input (default: "ctrl+space"). Speech streams
    /// to Nari and the transcript is sent as a prompt. Set "" to disable.
    pub voice_input: String,
    /// Session picker Enter action: "current-terminal" (default) or "new-terminal".
    /// Ctrl+Enter performs the alternate action.
    pub session_picker_enter: SessionPickerResumeAction,
}

impl Default for KeybindingsConfig {
    fn default() -> Self {
        // Pull platform-appropriate defaults from the single source of truth in
        // `keybindings.rs`. This is where the macOS vs Windows/Linux split takes
        // effect: each field resolves to its own platform's default binding.
        let p = KeybindingPlatform::current();
        let get = |id: &str, fallback: &'static str| {
            default_binding(id, p).unwrap_or(fallback).to_string()
        };
        Self {
            scroll_up: get("scroll_up", "ctrl+k"),
            scroll_down: get("scroll_down", "ctrl+j"),
            scroll_page_up: get("scroll_page_up", "alt+u"),
            scroll_page_down: get("scroll_page_down", "alt+d"),
            model_switch_next: get("model_switch_next", "ctrl+tab"),
            model_switch_prev: get("model_switch_prev", "ctrl+shift+tab"),
            fallback_switch: get("fallback_switch", "ctrl+y"),
            effort_increase: get("effort_increase", "alt+right"),
            effort_decrease: get("effort_decrease", "alt+left"),
            speed_increase: get("speed_increase", "alt+up"),
            speed_decrease: get("speed_decrease", "alt+down"),
            centered_toggle: get("centered_toggle", "alt+c"),
            scroll_prompt_up: get("scroll_prompt_up", "ctrl+["),
            scroll_prompt_down: get("scroll_prompt_down", "ctrl+]"),
            scroll_bookmark: get("scroll_bookmark", "ctrl+g"),
            auto_poke_toggle: get("auto_poke_toggle", "ctrl+p"),
            scroll_up_fallback: get("scroll_up_fallback", ""),
            scroll_down_fallback: get("scroll_down_fallback", ""),
            workspace_left: get("workspace_left", "alt+h"),
            workspace_down: get("workspace_down", "alt+j"),
            workspace_up: get("workspace_up", "alt+k"),
            workspace_right: get("workspace_right", "alt+l"),
            side_panel_toggle: get("side_panel_toggle", "alt+m"),
            copy_selection_toggle: get("copy_selection_toggle", "alt+y"),
            diagram_pane_toggle: get("diagram_pane_toggle", "alt+t"),
            diagram_pane_visibility_toggle: get("diagram_pane_visibility_toggle", "alt+shift+m"),
            typing_scroll_lock_toggle: get("typing_scroll_lock_toggle", "alt+s"),
            diff_mode_cycle: get("diff_mode_cycle", ""),
            commit_log: get("commit_log", "alt+g"),
            info_widget_toggle: get("info_widget_toggle", "alt+i"),
            todo_card_toggle: get("todo_card_toggle", "alt+x"),
            swarm_panel_focus: get("swarm_panel_focus", "alt+n"),
            new_terminal: get("new_terminal", ""),
            open_resume: get(
                "open_resume",
                if cfg!(target_os = "macos") {
                    "cmd+b"
                } else {
                    "alt+r"
                },
            ),
            voice_input: get("voice_input", "ctrl+space"),
            session_picker_enter: SessionPickerResumeAction::CurrentTerminal,
        }
    }
}
/// Display/UI configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NativeScrollbarConfig {
    /// Show a native terminal scrollbar in the chat viewport (default: true)
    pub chat: bool,
    /// Show a native terminal scrollbar in the side panel (default: true)
    pub side_panel: bool,
}
impl Default for NativeScrollbarConfig {
    fn default() -> Self {
        Self {
            chat: true,
            side_panel: true,
        }
    }
}
fn default_true() -> bool {
    true
}

/// Runtime feature toggles
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct FeatureConfig {
    /// Check for and install jcode updates during startup (default: true).
    /// Set this to false for the persistent equivalent of `--no-update`.
    pub check_updates: bool,
    /// Enable memory retrieval/extraction features (default: true)
    pub memory: bool,
    /// Enable swarm coordination features (default: true)
    pub swarm: bool,
    /// Enable Mermaid rendering and Mermaid-specific model guidance (default: true)
    pub mermaid: bool,
    /// Default state of auto-poke (automatic follow-up when the model stops with
    /// incomplete todos). `/poke on` / `/poke off` still override this per session
    /// (default: true)
    pub auto_poke: bool,
    /// Opt in to automatic todo quality reviews (weak-point digests, confidence,
    /// spike, ownership, long-session). Requires auto-poke. Default: false.
    pub todo_gate_digest: bool,
    /// Show hypothetical disabled-gate findings in todo completion reports (default: false).
    /// Display only: does not enable gates or follow-up turns.
    pub todo_gate_diagnostics: bool,
    /// Inject timestamps into user messages and tool results sent to the model (default: true)
    pub message_timestamps: bool,
    /// Persist auto-recalled memory injections into normal session history instead of sending
    /// them as request-only ephemeral suffix messages (default: false)
    pub persist_memory_injections: bool,
    /// In-chat notice for each meaningful KV cache miss (low/zero reads, route,
    /// expiry, harness prefix changes). First fills and missing telemetry are not
    /// misses. Unexplained harness changes warn, others inform (default: true).
    pub kv_cache_miss_notices: bool,
    /// Fold large tool output once at capture; sent history stays frozen, so
    /// prompt caches stay valid (default: false).
    pub output_folding: bool,
    /// Enable the ask_user decision chooser (default: true). When disabled,
    /// ask_user never blocks: the tool tells the agent the chooser is off so
    /// it asks in plain text instead.
    pub decisions: bool,
    /// How long ask_user waits for the user before auto-picking the first
    /// option, in seconds. `0` (default) blocks forever until the user
    /// answers, the client disconnects, or the turn is shut down.
    pub decision_timeout_secs: u64,
    /// Update channel: "stable" (default), "preview" (v1 previews), or "main" (latest commits).
    pub update_channel: UpdateChannel,
    /// Run sessions on the serverless runtime. `None` = never chose (off).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serverless: Option<bool>,
}

impl Default for FeatureConfig {
    fn default() -> Self {
        Self {
            check_updates: true,
            memory: true,
            swarm: true,
            mermaid: true,
            auto_poke: true,
            todo_gate_digest: false,
            todo_gate_diagnostics: false,
            message_timestamps: true,
            persist_memory_injections: false,
            kv_cache_miss_notices: true,
            output_folding: false,
            decisions: true,
            decision_timeout_secs: 0,
            update_channel: UpdateChannel::default(),
            serverless: None,
        }
    }
}

mod web_search;
pub use web_search::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderConfig {
    /// Default model to use (e.g. "claude-opus-4-8", "copilot:claude-opus-4.6")
    pub default_model: Option<String>,
    /// Default provider to use (claude|openai|copilot|openrouter)
    pub default_provider: Option<String>,
    /// Persist user-initiated model switches back to config.toml so new sessions use them.
    pub persist_model_switch: bool,
    /// Explicit OpenAI effort override. Unset selects persistent where supported, otherwise low if available.
    pub openai_reasoning_effort: Option<String>,
    /// Reasoning effort for Anthropic Messages API output_config (none|low|medium|high|xhigh; max aliases to strongest supported)
    pub anthropic_reasoning_effort: Option<String>,
    /// Request one-hour Anthropic prompt caching instead of five minutes.
    pub anthropic_cache_ttl_1h: bool,
    /// OpenAI transport mode (auto|websocket|https)
    pub openai_transport: Option<String>,
    /// OpenAI service tier override (priority|ultrafast|flex|off). Ultrafast is opt-in.
    pub openai_service_tier: Option<String>,
    /// OpenAI native compaction mode: "auto", "explicit", or "off".
    pub openai_native_compaction_mode: String,
    /// Token threshold at which OpenAI auto native compaction should trigger.
    pub openai_native_compaction_threshold_tokens: usize,
    /// Preserve provider-native reasoning/thinking items for future-turn context when supported.
    pub preserve_reasoning_context: bool,
    /// How to handle cross-provider failover when the same input would be resent elsewhere.
    pub cross_provider_failover: CrossProviderFailoverMode,
    /// Skip the cross-provider countdown for definitive exhausted usage only.
    /// Manual cross-provider failover still disables automatic switching.
    pub exhausted_usage_immediate_failover: bool,
    /// Prefer bounded same-account retries for recoverable Anthropic rate limits
    /// before rotating to another account. Long reset delays still yield.
    pub anthropic_retry_recoverable_rate_limits: bool,
    /// Whether jcode should automatically try another account on the same provider
    /// before falling back to a different provider.
    pub same_provider_account_failover: bool,
    /// Automatically redeem an earned OpenAI banked reset when weekly OAuth
    /// usage is exhausted. Never purchases credits. Enabled by default.
    pub openai_auto_banked_reset: bool,
    /// Automatically redeem earned Anthropic Fable resets for exhausted weekly
    /// OAuth usage. Never purchases credits. Disabled by default.
    pub anthropic_auto_fable_reset: bool,
    /// Preserve earned resets while the account pool router has another ready route.
    /// Applies to both OpenAI and Anthropic automatic resets. Default: true.
    pub auto_reset_only_when_no_routes: bool,
    /// When set, only eligible routes with priority below this tier precede a reset.
    /// Overrides auto_reset_only_when_no_routes.
    pub auto_reset_before_priority: Option<u32>,
    /// Copilot premium request mode: "normal", "one", or "zero"
    /// "zero" means all requests are free (no premium requests consumed)
    pub copilot_premium: Option<String>,
    /// Pin the `gemini` provider to Code Assist OAuth even when a Gemini
    /// Developer API key (`gemini.env` / `GEMINI_API_KEY`) is present. Without
    /// this an API key silently wins and every turn bills per token on the
    /// key's project. `JCODE_GEMINI_FORCE_OAUTH` overrides this value.
    pub gemini_force_oauth: bool,
    /// Google Cloud project for Gemini Code Assist OAuth. Workspace accounts
    /// require one; without it every turn fails with "requires setting
    /// GOOGLE_CLOUD_PROJECT". `GOOGLE_CLOUD_PROJECT` (or its legacy `_ID`
    /// alias) overrides this value. Config values are never exported to env.
    pub gemini_project: Option<String>,
    /// When set (non-empty), /model only lists routes from these providers.
    /// Entries match provider labels ("openai", "anthropic", "copilot",
    /// "openrouter", ...), api methods ("claude-oauth",
    /// "openai-compatible:myprofile", ...), or openai-compatible profile ids
    /// ("myprofile"). The active model's routes always stay visible.
    pub model_picker_providers: Option<Vec<String>>,
    /// Providers to hide entirely, e.g. `["cursor"]`. A hidden provider is
    /// reported as not configured even when credentials exist on disk, so it
    /// never appears in the account list, `/model`, or automatic failover.
    pub hidden_providers: Vec<String>,
    /// Max seconds to wait for streaming data before timing out a request with
    /// no data received. Base budget only: high reasoning efforts scale it up
    /// automatically (see `jcode_base::provider::stream_idle_timeout_for_effort`).
    /// Default: 180. Overridable via `JCODE_STREAM_IDLE_TIMEOUT_SECS`.
    pub stream_idle_timeout_secs: u64,
    /// Maximum request attempts for transient provider errors, including the
    /// initial attempt. Default: 8. Overridable via `JCODE_MAX_RETRIES`.
    pub max_retries: u32,
    /// Maximum exponential-backoff delay between transient-error retries.
    /// Default: 30 seconds. Overridable via `JCODE_RETRY_BACKOFF_CAP_SECS`.
    pub retry_backoff_cap_secs: u64,
    /// Request-body compression policy: "auto" (compress only when the
    /// measured uplink makes it faster), "always", or "off". Applies only to
    /// endpoints verified to accept it: gzip (Anthropic, ChatGPT HTTPS), zstd
    /// (OpenAI API), and WebSocket permessage-deflate (Responses sockets).
    /// Overridable via `JCODE_REQUEST_COMPRESSION`.
    pub request_compression: String,
    /// Global `User-Agent` override for provider HTTP requests. Provider
    /// profiles that set their own `user_agent` take precedence over this.
    pub user_agent: Option<String>,
    /// Global extra HTTP headers applied to provider requests. Provider
    /// profiles' own `headers` take precedence per header name.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub headers: std::collections::BTreeMap<String, String>,
    /// Header names mapped to candidate values; one candidate is picked at
    /// random per outgoing request, overriding any same-named `headers` entry.
    /// Provider profiles' own `random_headers` take precedence per header name.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub random_headers: std::collections::BTreeMap<String, Vec<String>>,
    /// Header names mapped to UTF-8 files with one candidate per nonblank line.
    /// Relative paths resolve from the config directory.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub random_header_files: std::collections::BTreeMap<String, String>,
    /// Rotate the random-header identity every N requests: 0 = disabled
    /// (default), 1 = new pick per request, N = keep the pick for N requests.
    /// A profile value wins when set; an omitted profile value inherits this.
    #[serde(default)]
    pub random_headers_rotation_requests: u64,
    /// Base delay (seconds) between auto-retry attempts after a remote request
    /// error. The actual backoff is linear: `base * attempt_number`. Default: 2.
    /// Overridable via `JCODE_AUTO_RETRY_BASE_DELAY_SECS`. Raise this for shared
    /// gateways that return 429 without a `retry-after` header, so retries are
    /// gentler instead of hammering the endpoint at 2s/4s/6s.
    #[serde(
        default = "default_auto_retry_base_delay_secs",
        deserialize_with = "deserialize_auto_retry_base_delay_secs"
    )]
    pub auto_retry_base_delay_secs: u64,
    /// Whether jcode should automatically retry transient remote failures.
    /// Default: true. Overridable via `JCODE_AUTO_RETRY_ENABLED`.
    pub auto_retry_enabled: bool,
    /// Maximum auto-retry attempts before giving up and surfacing the error.
    /// Default: 3. Overridable via `JCODE_AUTO_RETRY_MAX_ATTEMPTS`. Raise this
    /// for shared services that need more time to free up capacity.
    pub auto_retry_max_attempts: u8,
    /// Whether the destructive-command risk gate is enabled.
    /// When enabled (default), the bash tool refuses catastrophic commands
    /// and requires justification for risky ones. When disabled, all commands
    /// run without the gate. Overridable via `JCODE_RISK_GATE_ENABLED`.
    #[serde(default = "default_risk_gate_enabled")]
    pub risk_gate_enabled: bool,
}

fn default_risk_gate_enabled() -> bool {
    true
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            default_model: None,
            default_provider: None,
            persist_model_switch: true,
            openai_reasoning_effort: None,
            anthropic_reasoning_effort: Some("low".to_string()),
            anthropic_cache_ttl_1h: true,
            openai_transport: None,
            openai_service_tier: Some("priority".to_string()),
            openai_native_compaction_mode: "auto".to_string(),
            openai_native_compaction_threshold_tokens: 200_000,
            preserve_reasoning_context: true,
            cross_provider_failover: CrossProviderFailoverMode::Countdown,
            exhausted_usage_immediate_failover: true,
            anthropic_retry_recoverable_rate_limits: true,
            same_provider_account_failover: true,
            openai_auto_banked_reset: true,
            anthropic_auto_fable_reset: false,
            auto_reset_only_when_no_routes: true,
            auto_reset_before_priority: None,
            copilot_premium: None,
            gemini_force_oauth: false,
            gemini_project: None,
            model_picker_providers: None,
            hidden_providers: Vec::new(),
            stream_idle_timeout_secs: 180,
            max_retries: 8,
            retry_backoff_cap_secs: 30,
            request_compression: "auto".to_string(),
            user_agent: None,
            headers: std::collections::BTreeMap::new(),
            random_headers: std::collections::BTreeMap::new(),
            random_header_files: std::collections::BTreeMap::new(),
            random_headers_rotation_requests: 0,
            auto_retry_base_delay_secs: 2,
            auto_retry_enabled: true,
            auto_retry_max_attempts: 3,
            risk_gate_enabled: true,
        }
    }
}

/// Ambient mode configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AmbientConfig {
    /// Enable ambient mode (default: false)
    pub enabled: bool,
    /// Provider override (default: auto-select)
    pub provider: Option<String>,
    /// Model override (default: provider's strongest)
    pub model: Option<String>,
    /// Allow API key usage (default: false, only OAuth)
    pub allow_api_keys: bool,
    /// Daily token budget when using API keys
    pub api_daily_budget: Option<u64>,
    /// Minimum interval between cycles in minutes (default: 5)
    pub min_interval_minutes: u32,
    /// Maximum interval between cycles in minutes (default: 120)
    pub max_interval_minutes: u32,
    /// Pause ambient when user has active session (default: true)
    pub pause_on_active_session: bool,
    /// Enable proactive work vs garden-only (default: true)
    pub proactive_work: bool,
    /// Proactive work branch prefix (default: "ambient/")
    pub work_branch_prefix: String,
    /// Show ambient cycle in a terminal window (default: true)
    pub visible: bool,
}

impl Default for AmbientConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: None,
            model: None,
            allow_api_keys: false,
            api_daily_budget: None,
            min_interval_minutes: 5,
            max_interval_minutes: 120,
            pause_on_active_session: true,
            proactive_work: true,
            work_branch_prefix: "ambient/".to_string(),
            visible: true,
        }
    }
}

/// Desktop notification configuration for interactive sessions.
///
/// Unlike `[safety]` (ambient-mode ntfy/email/channel notifications), this
/// section controls lightweight local desktop notifications for the normal
/// interactive TUI, e.g. "agent finished a long turn".
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationsConfig {
    /// Send a desktop notification when an agent turn completes (default: true).
    /// Notifications fire only for long turns (see thresholds below) and, by
    /// default, only while the terminal window is unfocused.
    pub turn_complete: bool,
    /// Minimum turn duration, in seconds, before a completed turn notifies
    /// (default: 120).
    pub turn_complete_min_secs: u64,
    /// Lower duration threshold, in seconds, used when the session has todos
    /// recorded, since todos indicate longer task-style work (default: 30).
    pub turn_complete_todo_min_secs: u64,
    /// Only notify while the terminal window is unfocused (default: true).
    /// Requires a terminal that reports focus events (most modern terminals).
    pub turn_complete_only_when_unfocused: bool,
    /// macOS Notification Center sound name played on turn completion
    /// (e.g. "Glass", "Ping", "Hero"). Empty string disables the sound.
    /// Ignored on non-macOS platforms. Default: "Glass".
    pub turn_complete_sound: String,
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        Self {
            turn_complete: true,
            turn_complete_min_secs: 120,
            turn_complete_todo_min_secs: 30,
            turn_complete_only_when_unfocused: true,
            turn_complete_sound: "Glass".to_string(),
        }
    }
}

/// Safety system & notification configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SafetyConfig {
    /// ntfy.sh topic name (required for push notifications)
    pub ntfy_topic: Option<String>,
    /// ntfy.sh server URL (default: https://ntfy.sh)
    pub ntfy_server: String,
    /// Enable desktop notifications via notify-send (default: true)
    pub desktop_notifications: bool,
    /// Enable email notifications (default: false)
    pub email_enabled: bool,
    /// Email recipient
    pub email_to: Option<String>,
    /// SMTP host (e.g. smtp.gmail.com)
    pub email_smtp_host: Option<String>,
    /// SMTP port (default: 587)
    pub email_smtp_port: u16,
    /// Email sender address
    pub email_from: Option<String>,
    /// SMTP password (prefer JCODE_SMTP_PASSWORD env var)
    pub email_password: Option<String>,
    /// IMAP host for receiving email replies (e.g. imap.gmail.com)
    pub email_imap_host: Option<String>,
    /// IMAP port (default: 993)
    pub email_imap_port: u16,
    /// Enable email reply → agent directive feature (default: false)
    pub email_reply_enabled: bool,
    /// Enable Telegram notifications (default: false)
    pub telegram_enabled: bool,
    /// Telegram bot token (from @BotFather)
    pub telegram_bot_token: Option<String>,
    /// Telegram chat ID to send messages to
    pub telegram_chat_id: Option<String>,
    /// Enable Telegram reply → agent directive feature (default: false)
    pub telegram_reply_enabled: bool,
    /// Enable Discord notifications (default: false)
    pub discord_enabled: bool,
    /// Discord bot token
    pub discord_bot_token: Option<String>,
    /// Discord channel ID to send messages to
    pub discord_channel_id: Option<String>,
    /// Discord bot user ID (for filtering own messages in polling)
    pub discord_bot_user_id: Option<String>,
    /// Enable Discord reply → agent directive feature (default: false)
    pub discord_reply_enabled: bool,
    /// Enable the Jade cloud relay channel (remote control via cloud mailbox, default: false)
    pub jade_relay_enabled: bool,
    /// Jade relay API base URL (e.g. https://...lambda-url.us-east-1.on.aws/)
    pub jade_relay_api_base: Option<String>,
    /// Jade relay bearer token (prefer JCODE_JADE_RELAY_TOKEN env var)
    pub jade_relay_token: Option<String>,
    /// Jade relay token id header (x-jade-token-id), used for fast token lookup
    pub jade_relay_token_id: Option<String>,
    /// Jade relay user id (channel scope; defaults to the token's user when omitted)
    pub jade_relay_user_id: Option<String>,
    /// Jade relay session id to bind this laptop's listener to (the channel = user_id/session_id)
    pub jade_relay_session_id: Option<String>,
    /// Enable Jade relay prompt → agent directive feature (default: false)
    pub jade_relay_reply_enabled: bool,
    /// Enable Jade relay device launch commands that open headed local sessions (default: false)
    pub jade_relay_launch_enabled: bool,
    /// Default working directory for remotely launched headed sessions
    pub jade_relay_launch_working_dir: Option<String>,
}

impl Default for SafetyConfig {
    fn default() -> Self {
        Self {
            ntfy_topic: None,
            ntfy_server: "https://ntfy.sh".to_string(),
            desktop_notifications: true,
            email_enabled: false,
            email_to: None,
            email_smtp_host: None,
            email_smtp_port: 587,
            email_from: None,
            email_password: None,
            email_imap_host: None,
            email_imap_port: 993,
            email_reply_enabled: false,
            telegram_enabled: false,
            telegram_bot_token: None,
            telegram_chat_id: None,
            telegram_reply_enabled: false,
            discord_enabled: false,
            discord_bot_token: None,
            discord_channel_id: None,
            discord_bot_user_id: None,
            discord_reply_enabled: false,
            jade_relay_enabled: false,
            jade_relay_api_base: None,
            jade_relay_token: None,
            jade_relay_token_id: None,
            jade_relay_user_id: None,
            jade_relay_session_id: None,
            jade_relay_reply_enabled: false,
            jade_relay_launch_enabled: false,
            jade_relay_launch_working_dir: None,
        }
    }
}

/// WebSocket gateway configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GatewayConfig {
    /// Enable the WebSocket gateway (default: false)
    pub enabled: bool,
    /// TCP port to listen on (default: 7643)
    pub port: u16,
    /// Bind address (default: 0.0.0.0)
    pub bind_addr: String,
}

impl Default for GatewayConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            port: 7643,
            bind_addr: "0.0.0.0".to_string(),
        }
    }
}

/// A single global launch hotkey: a chord plus the directory it opens jcode in.
///
/// `dir` is usually an absolute path, but a few sentinels keep dynamic targets
/// working without rewriting config on every launch:
/// - `$HOME` -> the user's home directory.
/// - `$LAST_DIR` -> the most recent non-home project directory jcode ran in.
/// - `$LAST_REPO` -> the most recent jcode repo (for self-dev).
///
/// `self_dev = true` opens the directory as a self-dev session (passes the
/// `self-dev` subcommand). `label` is an optional human name used in notices.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LaunchHotkeyEntry {
    /// jcode-style chord string, e.g. `cmd+;`, `cmd+[`, `cmd+shift+'`.
    pub chord: String,
    /// Directory to open (absolute path or a `$HOME`/`$LAST_DIR`/`$LAST_REPO`
    /// sentinel).
    pub dir: String,
    /// Optional short label (e.g. the repo's directory name) for notices.
    #[serde(default)]
    pub label: String,
    /// Open as a self-dev session instead of a normal session.
    #[serde(default)]
    pub self_dev: bool,
}

/// Configuration for the global "launch a new jcode" hotkeys (macOS).
///
/// When `entries` is empty, jcode uses its built-in defaults (`Cmd+;` -> home,
/// `Cmd+'` -> last project, `Cmd+Shift+'` -> self-dev). Auto-import can bake a
/// richer, per-repo mapping here once: the top repo on `Cmd+;`, home on
/// `Cmd+'`, and the next repos on `Cmd+[` / `Cmd+]` / `Cmd+\`. Once baked the
/// mapping is static and does not move around as the user's activity changes.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct LaunchHotkeysConfig {
    /// Whether the global launch hotkeys are installed at all. `None` means
    /// "not decided yet" (fall back to the legacy auto-install gating); `Some`
    /// is an explicit user/import choice.
    pub enabled: Option<bool>,
    /// Explicit chord -> directory mapping. Empty = use built-in defaults.
    pub entries: Vec<LaunchHotkeyEntry>,
    /// Set true once auto-import has populated `entries`, so we only bake the
    /// per-repo mapping a single time and never clobber later user edits.
    pub imported: bool,
}

/// Default base refresh TTL for the `@file` mention index, in seconds.
pub const DEFAULT_FILE_MENTION_REFRESH_TTL_SECS: u64 = 30;
/// Default maximum number of suggestions shown in the `@file` popover.
pub const DEFAULT_FILE_MENTION_MAX_RESULTS: usize = 15;
/// Default cap on indexed files per workspace.
pub const DEFAULT_FILE_MENTION_MAX_FILES: usize = 5_000;

fn default_file_mention_refresh_ttl_secs() -> u64 {
    DEFAULT_FILE_MENTION_REFRESH_TTL_SECS
}

fn default_file_mention_max_results() -> usize {
    DEFAULT_FILE_MENTION_MAX_RESULTS
}

fn default_file_mention_max_files() -> usize {
    DEFAULT_FILE_MENTION_MAX_FILES
}

/// Configuration for the `@file` mention picker (at-file completions).
///
/// Controls index refresh cadence and result-set sizing. All values are
/// optional tuning knobs; every field falls back to the built-in default when
/// unset, and zero values are treated as "use the default" by the consumers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileMentionConfig {
    /// Base index refresh TTL in seconds. Large workspaces use a multiple of
    /// this value so expensive rebuilds happen less often.
    #[serde(default = "default_file_mention_refresh_ttl_secs")]
    pub refresh_ttl_secs: u64,
    /// Maximum suggestions returned per query (popover list size).
    #[serde(default = "default_file_mention_max_results")]
    pub max_results: usize,
    /// Maximum files collected into the per-workspace index (safety cap).
    #[serde(default = "default_file_mention_max_files")]
    pub max_files: usize,
}

impl Default for FileMentionConfig {
    fn default() -> Self {
        Self {
            refresh_ttl_secs: DEFAULT_FILE_MENTION_REFRESH_TTL_SECS,
            max_results: DEFAULT_FILE_MENTION_MAX_RESULTS,
            max_files: DEFAULT_FILE_MENTION_MAX_FILES,
        }
    }
}

#[cfg(test)]
#[path = "reasoning_display_defaults_tests.rs"]
mod reasoning_display_defaults_tests;

#[cfg(test)]
mod exhausted_usage_failover_tests {
    use super::*;

    #[test]
    fn exhaustion_immediate_defaults_on_and_is_independent_of_manual_mode() {
        let defaults: ProviderConfig = serde_json::from_str("{}").unwrap();
        assert!(defaults.exhausted_usage_immediate_failover);
        assert!(defaults.anthropic_retry_recoverable_rate_limits);
        let rotate: ProviderConfig =
            serde_json::from_str(r#"{"anthropic_retry_recoverable_rate_limits":false}"#).unwrap();
        assert!(!rotate.anthropic_retry_recoverable_rate_limits);
        let countdown: ProviderConfig =
            serde_json::from_str(r#"{"exhausted_usage_immediate_failover":false}"#).unwrap();
        assert!(!countdown.exhausted_usage_immediate_failover);
        assert_eq!(
            countdown.cross_provider_failover,
            CrossProviderFailoverMode::Countdown
        );
        let manual: ProviderConfig =
            serde_json::from_str(r#"{"cross_provider_failover":"manual"}"#).unwrap();
        assert!(manual.exhausted_usage_immediate_failover);
        assert_eq!(
            manual.cross_provider_failover,
            CrossProviderFailoverMode::Manual
        );
    }
}

#[cfg(test)]
mod reasoning_map_tests {
    use super::*;

    fn parse(json: &str) -> ReasoningEffortMapConfig {
        serde_json::from_str(json).expect("reasoning map should parse")
    }

    #[test]
    fn reasoning_map_parses_opencode_style_levels() {
        let map = parse(
            r#"{
            "xhigh": {"reasoningEffort": "xhigh"},
            "high": {"reasoningEffort": "high"},
            "none": {"reasoningEffort": "none"},
            "medium": {"disabled": true},
            "low": {"disabled": true}
        }"#,
        );

        assert_eq!(map.resolve("xhigh").as_deref(), Some("xhigh"));
        assert_eq!(map.resolve("high").as_deref(), Some("high"));
        assert_eq!(map.resolve("none").as_deref(), Some("none"));
        // Listed-but-disabled rungs are rejected by resolve.
        assert_eq!(map.resolve("medium"), None);
        assert_eq!(map.resolve("low"), None);
        assert!(map.is_disabled("medium"));
        assert!(map.is_disabled("low"));
        assert!(!map.is_disabled("xhigh"));
        // Unlisted rungs are neither disabled nor resolvable: callers fall
        // back to their built-in ladder behavior for them.
        assert!(!map.is_disabled("minimal"));
        assert_eq!(map.resolve("minimal"), None);
        assert!(!map.is_disabled("max"));
        assert_eq!(map.resolve("max"), None);
        assert!(!map.is_empty());
        // rungs() lists all configured rungs in ladder order.
        let rung_keys: Vec<&str> = map.rungs().map(|(key, _)| key).collect();
        assert_eq!(rung_keys, vec!["none", "low", "medium", "high", "xhigh"]);
    }

    #[test]
    fn reasoning_map_accepts_snake_case_alias_and_trims_wire_values() {
        let map = parse(r#"{"max": {"reasoning_effort": "  turbo  "}}"#);
        assert_eq!(map.resolve("max").as_deref(), Some("turbo"));
    }

    #[test]
    fn reasoning_map_unknown_rung_key_is_rejected() {
        let result = serde_json::from_str::<ReasoningEffortMapConfig>(
            r#"{"turbo": {"reasoningEffort": "ultra"}}"#,
        );
        assert!(result.is_err(), "unknown rung key must fail parsing");
    }

    #[test]
    fn reasoning_map_without_levels_is_empty() {
        let map: ReasoningEffortMapConfig = ReasoningEffortMapConfig::default();
        assert!(map.is_empty());
        let map = parse("{}");
        assert!(map.is_empty());
    }

    #[test]
    fn reasoning_map_round_trips_through_serde() {
        let map = parse(
            r#"{
            "xhigh": {"reasoningEffort": "xhigh"},
            "medium": {"disabled": true}
        }"#,
        );
        let serialized = serde_json::to_string(&map).expect("serialize");
        let reparsed: ReasoningEffortMapConfig =
            serde_json::from_str(&serialized).expect("reparse");
        assert_eq!(reparsed, map);
    }
}
