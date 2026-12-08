//! `[display]` section of the config: TUI/CLI presentation settings.

use crate::{
    DiagramDisplayMode, DiffDisplayMode, LatexRenderingMode, MarkdownSpacingMode,
    NativeScrollbarConfig, ReasoningDisplayMode, default_true,
};
use serde::{Deserialize, Serialize};

/// Display/UI configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DisplayConfig {
    /// How to display file diffs (off/inline/full-inline/file, default: inline)
    #[serde(deserialize_with = "crate::serde_lenient::lenient_enum")]
    pub diff_mode: DiffDisplayMode,
    /// Legacy: "show_diffs = true/false" maps to diff_mode inline/off
    #[serde(default)]
    pub(crate) show_diffs: Option<bool>,
    /// Queue mode by default - wait until done before sending (default: false)
    pub queue_mode: bool,
    /// Automatically reload the remote server when a newer server binary is detected (default: true)
    pub auto_server_reload: bool,
    /// Capture mouse events (default: true). Enables scroll wheel but disables terminal selection.
    pub mouse_capture: bool,
    /// Enable debug socket for external control (default: false)
    pub debug_socket: bool,
    /// Render emoji in terminal-facing TUI and CLI output (default: true)
    pub emoji: bool,
    /// Center all content (default: false)
    pub centered: bool,
    /// Show thinking/reasoning content by default (default: true)
    pub show_thinking: bool,
    /// Remove blank rows before thinking activity (default: false).
    /// Applies to retained, embedded assistant, and live-streaming reasoning.
    pub compact_thinking: bool,
    /// How to display reasoning/thinking content (off/full/current).
    /// When unset, falls back to `show_thinking` (true => full, false => off).
    #[serde(
        default,
        deserialize_with = "crate::serde_lenient::lenient_optional_enum"
    )]
    pub(crate) reasoning_display: Option<ReasoningDisplayMode>,
    /// How to display mermaid diagrams (none/margin/pinned, default: none).
    /// `none` still renders diagrams inline in the transcript via the inline
    /// image pipeline; `margin`/`pinned` add dedicated widget placements.
    #[serde(deserialize_with = "crate::serde_lenient::lenient_enum")]
    pub diagram_mode: DiagramDisplayMode,
    /// Markdown block spacing style (compact/document, default: compact)
    #[serde(deserialize_with = "crate::serde_lenient::lenient_enum")]
    pub markdown_spacing: MarkdownSpacingMode,
    /// Append link destinations after Markdown link labels (default: false).
    pub show_link_urls: bool,
    /// LaTeX rendering style (none/unicode/image, default: image)
    #[serde(deserialize_with = "crate::serde_lenient::lenient_enum")]
    pub latex_rendering: LatexRenderingMode,
    /// Pin read images to side pane (default: true)
    pub pin_images: bool,
    /// Pin the full session todo list to the top of the chat transcript while
    /// it scrolls, like the sticky previous-prompt preview (default: true)
    #[serde(default = "default_true")]
    pub pin_todos: bool,
    /// Show idle animation before first prompt (default: false)
    pub idle_animation: bool,
    /// Briefly animate user prompt line when it enters viewport (default: true)
    pub prompt_entry_animation: bool,
    /// Disable specific animation variants by name (e.g. ["donut", "orbit_rings"])
    pub disabled_animations: Vec<String>,
    /// Performance tier override: auto/full/reduced/minimal (default: auto)
    pub performance: String,
    /// FPS for animations (startup, idle donut): 1-120 (default: 60)
    pub animation_fps: u32,
    /// FPS for active redraw (processing, streaming): 1-120 (default: 30)
    pub redraw_fps: u32,
    /// Show a truncated preview of the previous prompt at the top when it scrolls out of view (default: true)
    pub prompt_preview: bool,
    /// Render swarm/file-activity notifications in a compact single-line form
    /// instead of the full multi-line card with diff preview (default: false)
    pub compact_notifications: bool,
    /// Override the Alt/Option label shown in copy badges. Empty = auto (⌥ on macOS, Alt elsewhere).
    pub copy_badge_alt_label: String,
    /// Show the full agentgrep tool output inline in the transcript instead of
    /// just the one-line summary (default: false)
    #[serde(default)]
    pub show_agentgrep_output: bool,
    /// Show up to the last three non-empty bash output lines beneath the tool
    /// summary (default: false).
    #[serde(default)]
    pub show_bash_output: bool,
    /// Show the dimmed technical detail (command, path, args) after the
    /// model-provided intent on tool rows (default: false). When off, rows
    /// that have an intent show only the intent; rows without an intent
    /// always fall back to the technical detail.
    #[serde(default)]
    pub tool_call_details: bool,
    /// Native terminal scrollbar configuration for scrollable panes
    pub native_scrollbars: NativeScrollbarConfig,
    /// Surface occasional "learn this keybinding" nudges when the user keeps
    /// performing an action the slow way (slash command) instead of using its
    /// configured shortcut (default: true). Set false to disable all such hints.
    #[serde(default = "default_true")]
    pub keybinding_hints: bool,
    /// Color theme: "auto" (detect terminal background), "dark", or "light".
    /// Auto queries the terminal's background color (OSC 11) at startup,
    /// periodically during the session, and on focus. Adapts jcode's palette
    /// when the terminal switches light/dark mode. Default: auto.
    #[serde(default)]
    pub theme: String,
    /// Per-role color overrides, e.g. `user = "#8ab4f8"`. Any TUI color can be
    /// configured: the named roles are substituted directly, and ad hoc shades
    /// used by widgets follow the role they belong to. Run `/colors` to list
    /// roles and `/colors harmony` to score the result.
    ///
    /// An empty map is not written: a bare `[display.colors]` header invites a
    /// second one to be appended by hand, and TOML rejects the duplicate, which
    /// makes the whole file unreadable.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub colors: std::collections::BTreeMap<String, String>,
    /// Opt-in active sessions manager: pressing Left arrow on an empty input
    /// opens a picker scoped to live (open) sessions, showing which are still
    /// working and which are ready for input (default: false). The `/active`
    /// command works regardless of this setting.
    #[serde(default)]
    pub active_sessions_manager: bool,
    /// Include transcripts discovered from other agent CLIs (Claude Code,
    /// Codex, Pi, OpenCode, Cursor) in the session picker so they can be
    /// resumed or imported (default: true). Set false to show only jcode's own
    /// sessions (issue #674).
    #[serde(default = "default_true")]
    pub external_sessions: bool,
    /// Open `/resume` filtered to sessions from the current project (same dir,
    /// subdirectories, sibling git worktrees) when it has any (default: false).
    /// Resume is intentionally global by default; `s` cycles filters either way.
    #[serde(default)]
    pub resume_project_scope: bool,
    /// Highlight and prioritize sessions whose last client transport closed
    /// within this many seconds in Resume (default: 30). Zero disables it.
    /// This uses socket-disconnect events, never transcript/message activity.
    pub resume_recent_close_seconds: u64,
    /// Which timestamp Resume shows as "x ago" and sorts by
    /// (message/activity/opened/created, default: message).
    #[serde(deserialize_with = "crate::serde_lenient::lenient_enum")]
    pub resume_time: ResumeTimeMode,
    /// What Resume does when the picked session is already shown by another
    /// local client window (off/move/replace, default: off).
    #[serde(deserialize_with = "crate::serde_lenient::lenient_enum")]
    pub resume_open_elsewhere: ResumeOpenElsewhere,
    /// Usage percentage wording: "left" (default) or "used".
    pub usage_display: String,
    /// Command whose stdout is shown as extra rows under the composer, like
    /// Claude Code's `statusLine.command`. Receives session JSON on stdin.
    /// Unset (default) turns the feature off.
    #[serde(
        default,
        deserialize_with = "crate::serde_lenient::lenient_optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub status_line_command: Option<String>,
    /// Kill the status line command after this many milliseconds (default: 1000).
    #[serde(
        default,
        deserialize_with = "crate::serde_lenient::lenient_optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub status_line_timeout_ms: Option<u64>,
    /// Rerun the status line command at least this often, in milliseconds
    /// (values below 1000 are raised to 1000). Unset: rerun on events only.
    #[serde(
        default,
        deserialize_with = "crate::serde_lenient::lenient_optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub status_line_refresh_ms: Option<u64>,
    /// Most status line rows to show (default: 2).
    #[serde(
        default,
        deserialize_with = "crate::serde_lenient::lenient_optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub status_line_max_rows: Option<u16>,
}

/// Resume behavior for a session another local client window already shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResumeOpenElsewhere {
    /// Attach a second client and leave the other window alone (default).
    #[default]
    #[serde(alias = "none", alias = "duplicate")]
    Off,
    /// Bring the existing window to the current workspace and focus it instead
    /// of attaching again. Needs compositor support (niri); otherwise behaves
    /// like `replace`.
    #[serde(alias = "bring")]
    Move,
    /// Resume as usual and close the other window's client.
    #[serde(alias = "close")]
    Replace,
}

impl ResumeOpenElsewhere {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "duplicate" => Some(Self::Off),
            "move" | "bring" => Some(Self::Move),
            "replace" | "close" => Some(Self::Replace),
            _ => None,
        }
    }
}

/// Timestamp used for Resume's "x ago" label and recency ordering.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResumeTimeMode {
    /// Newest conversation message of any role: prompts, replies, tool
    /// results (default). Opening a session without working does not count.
    #[default]
    #[serde(alias = "messages", alias = "last_message")]
    Message,
    /// Newest of the last message and the last open/resume.
    Activity,
    /// Last time the session was opened, resumed, or attached.
    #[serde(alias = "active", alias = "resumed")]
    Opened,
    /// When the session was created.
    Created,
}

impl ResumeTimeMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "message" | "messages" | "last_message" => Some(Self::Message),
            "activity" => Some(Self::Activity),
            "opened" | "active" | "resumed" => Some(Self::Opened),
            "created" => Some(Self::Created),
            _ => None,
        }
    }
}
impl Default for DisplayConfig {
    fn default() -> Self {
        Self {
            diff_mode: DiffDisplayMode::default(),
            show_diffs: None,
            pin_images: true,
            pin_todos: true,
            queue_mode: false,
            auto_server_reload: true,
            mouse_capture: true,
            debug_socket: false,
            emoji: true,
            centered: false,
            show_thinking: true,
            compact_thinking: false,
            reasoning_display: Some(ReasoningDisplayMode::Full),
            diagram_mode: DiagramDisplayMode::default(),
            markdown_spacing: MarkdownSpacingMode::default(),
            show_link_urls: false,
            latex_rendering: LatexRenderingMode::default(),
            idle_animation: false,
            prompt_entry_animation: true,
            disabled_animations: Vec::new(),
            performance: String::new(),
            animation_fps: 60,
            redraw_fps: 60,
            prompt_preview: true,
            compact_notifications: false,
            copy_badge_alt_label: String::new(),
            show_agentgrep_output: false,
            show_bash_output: false,
            tool_call_details: false,
            native_scrollbars: NativeScrollbarConfig::default(),
            keybinding_hints: true,
            theme: String::new(),
            colors: std::collections::BTreeMap::new(),
            active_sessions_manager: false,
            external_sessions: true,
            resume_project_scope: false,
            resume_recent_close_seconds: 30,
            resume_time: ResumeTimeMode::default(),
            resume_open_elsewhere: ResumeOpenElsewhere::default(),
            usage_display: "left".to_string(),
            status_line_command: None,
            status_line_timeout_ms: None,
            status_line_refresh_ms: None,
            status_line_max_rows: None,
        }
    }
}
impl DisplayConfig {
    pub fn apply_legacy_compat(&mut self) {
        if let Some(show) = self.show_diffs.take() {
            self.diff_mode = if show {
                DiffDisplayMode::Inline
            } else {
                DiffDisplayMode::Off
            };
        }
    }

    /// Resolve the effective reasoning display mode. Prefers the explicit
    /// `reasoning_display` field, falling back to the legacy `show_thinking`
    /// boolean (true => Full, false => Off) when unset.
    pub fn reasoning_display(&self) -> ReasoningDisplayMode {
        self.reasoning_display.unwrap_or(if self.show_thinking {
            ReasoningDisplayMode::Full
        } else {
            ReasoningDisplayMode::Off
        })
    }

    /// Whether the user explicitly chose a reasoning display mode, as opposed
    /// to inheriting the legacy `show_thinking` fallback. Front-ends use this
    /// to apply their own default without overriding a deliberate choice.
    pub fn has_explicit_reasoning_display(&self) -> bool {
        self.reasoning_display.is_some()
    }

    /// Set the reasoning display mode and keep `show_thinking` in sync so the
    /// provider request path (which still keys off `show_thinking`) requests
    /// reasoning whenever any display mode is active.
    pub fn set_reasoning_display(&mut self, mode: ReasoningDisplayMode) {
        self.reasoning_display = Some(mode);
        self.show_thinking = !matches!(mode, ReasoningDisplayMode::Off);
    }

    /// Whether reasoning content should be generated/requested at all.
    pub fn reasoning_enabled(&self) -> bool {
        !matches!(self.reasoning_display(), ReasoningDisplayMode::Off)
    }

    pub fn usage_display_used(&self) -> bool {
        self.usage_display.eq_ignore_ascii_case("used")
    }

    pub fn status_line_command(&self) -> Option<&str> {
        self.status_line_command
            .as_deref()
            .map(str::trim)
            .filter(|command| !command.is_empty())
    }

    pub fn status_line_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_millis(
            self.status_line_timeout_ms
                .unwrap_or(STATUS_LINE_DEFAULT_TIMEOUT_MS)
                .clamp(50, 30_000),
        )
    }

    pub fn status_line_refresh(&self) -> Option<std::time::Duration> {
        self.status_line_refresh_ms
            .map(|ms| std::time::Duration::from_millis(ms.max(STATUS_LINE_MIN_REFRESH_MS)))
    }

    pub fn status_line_max_rows(&self) -> usize {
        usize::from(
            self.status_line_max_rows
                .unwrap_or(STATUS_LINE_DEFAULT_MAX_ROWS)
                .clamp(1, 8),
        )
    }
}

const STATUS_LINE_DEFAULT_TIMEOUT_MS: u64 = 1000;
const STATUS_LINE_DEFAULT_MAX_ROWS: u16 = 2;
const STATUS_LINE_MIN_REFRESH_MS: u64 = 1000;

#[cfg(test)]
mod tests {
    use super::DisplayConfig;
    use crate::ReasoningDisplayMode;

    #[test]
    fn link_urls_are_opt_in_and_roundtrip() {
        assert!(!DisplayConfig::default().show_link_urls);
        let missing: DisplayConfig = serde_json::from_str("{}").unwrap();
        assert!(!missing.show_link_urls);
        for value in [true, false] {
            let config: DisplayConfig = serde_json::from_value(serde_json::json!({
                "show_link_urls": value
            }))
            .unwrap();
            assert_eq!(config.show_link_urls, value);
            let roundtrip: DisplayConfig =
                serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
            assert_eq!(roundtrip.show_link_urls, value);
        }
    }

    #[test]
    fn resume_time_defaults_to_message_and_parses_modes() {
        use super::ResumeTimeMode;
        let missing: DisplayConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(missing.resume_time, ResumeTimeMode::Message);
        for (raw, mode) in [
            ("message", ResumeTimeMode::Message),
            ("activity", ResumeTimeMode::Activity),
            ("opened", ResumeTimeMode::Opened),
            ("created", ResumeTimeMode::Created),
        ] {
            let config: DisplayConfig =
                serde_json::from_value(serde_json::json!({ "resume_time": raw })).unwrap();
            assert_eq!(config.resume_time, mode);
            assert_eq!(ResumeTimeMode::parse(raw), Some(mode));
        }
        let bogus: DisplayConfig =
            serde_json::from_value(serde_json::json!({ "resume_time": "bogus" })).unwrap();
        assert_eq!(bogus.resume_time, ResumeTimeMode::Message);
    }

    #[test]
    fn resume_open_elsewhere_defaults_to_off_and_parses_modes() {
        use super::ResumeOpenElsewhere;
        let missing: DisplayConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(missing.resume_open_elsewhere, ResumeOpenElsewhere::Off);
        for (raw, mode) in [
            ("off", ResumeOpenElsewhere::Off),
            ("move", ResumeOpenElsewhere::Move),
            ("replace", ResumeOpenElsewhere::Replace),
        ] {
            let config: DisplayConfig =
                serde_json::from_value(serde_json::json!({ "resume_open_elsewhere": raw }))
                    .unwrap();
            assert_eq!(config.resume_open_elsewhere, mode);
            assert_eq!(ResumeOpenElsewhere::parse(raw), Some(mode));
        }
        let bogus: DisplayConfig =
            serde_json::from_value(serde_json::json!({ "resume_open_elsewhere": "bogus" }))
                .unwrap();
        assert_eq!(bogus.resume_open_elsewhere, ResumeOpenElsewhere::Off);
    }

    #[test]
    fn recent_close_window_defaults_to_thirty_and_is_configurable() {
        let missing: DisplayConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(missing.resume_recent_close_seconds, 30);
        for seconds in [0, 5, 120] {
            let config: DisplayConfig = serde_json::from_value(serde_json::json!({
                "resume_recent_close_seconds": seconds
            }))
            .unwrap();
            assert_eq!(config.resume_recent_close_seconds, seconds);
        }
    }

    #[test]
    fn thinking_is_shown_in_full_by_default() {
        let default = DisplayConfig::default();
        assert!(default.show_thinking);
        assert_eq!(default.reasoning_display(), ReasoningDisplayMode::Full);

        let missing: DisplayConfig = serde_json::from_str("{}").expect("display config");
        assert!(missing.show_thinking);
        assert_eq!(missing.reasoning_display(), ReasoningDisplayMode::Full);
    }

    #[test]
    fn compact_thinking_is_opt_in() {
        assert!(!DisplayConfig::default().compact_thinking);
        let missing: DisplayConfig = serde_json::from_str("{}").unwrap();
        assert!(!missing.compact_thinking);
        let enabled: DisplayConfig = serde_json::from_str(r#"{"compact_thinking":true}"#).unwrap();
        assert!(enabled.compact_thinking);
        let roundtrip: DisplayConfig =
            serde_json::from_str(&serde_json::to_string(&enabled).unwrap()).unwrap();
        assert!(roundtrip.compact_thinking);
    }

    #[test]
    fn todos_are_pinned_by_default_but_can_be_disabled() {
        assert!(DisplayConfig::default().pin_todos);

        let missing: DisplayConfig = serde_json::from_str("{}").expect("display config");
        assert!(missing.pin_todos);

        let disabled: DisplayConfig =
            serde_json::from_str(r#"{"pin_todos":false}"#).expect("display config");
        assert!(!disabled.pin_todos);
    }

    #[test]
    fn status_line_is_off_by_default() {
        let missing: DisplayConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(missing.status_line_command(), None);
        assert_eq!(missing.status_line_timeout().as_millis(), 1000);
        assert_eq!(missing.status_line_max_rows(), 2);
        assert_eq!(missing.status_line_refresh(), None);
        let blank: DisplayConfig =
            serde_json::from_str(r#"{"status_line_command":"   "}"#).unwrap();
        assert_eq!(blank.status_line_command(), None);
        assert!(
            !serde_json::to_string(&missing)
                .unwrap()
                .contains("status_line")
        );
    }

    #[test]
    fn status_line_settings_parse_clamp_and_roundtrip() {
        let config: DisplayConfig = serde_json::from_str(
            r#"{"status_line_command":"statusline --flag","status_line_timeout_ms":250,"status_line_max_rows":3}"#,
        )
        .unwrap();
        assert_eq!(config.status_line_command(), Some("statusline --flag"));
        assert_eq!(config.status_line_timeout().as_millis(), 250);
        assert_eq!(config.status_line_max_rows(), 3);
        let roundtrip: DisplayConfig =
            serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(roundtrip.status_line_command(), Some("statusline --flag"));
        assert_eq!(roundtrip.status_line_max_rows(), 3);

        let extreme: DisplayConfig =
            serde_json::from_str(r#"{"status_line_timeout_ms":0,"status_line_max_rows":500}"#)
                .unwrap();
        assert_eq!(extreme.status_line_timeout().as_millis(), 50);
        assert_eq!(extreme.status_line_max_rows(), 8);
    }

    #[test]
    fn status_line_refresh_is_opt_in_and_clamped_to_one_second() {
        let refresh = |json: &str| {
            serde_json::from_str::<DisplayConfig>(json)
                .unwrap()
                .status_line_refresh()
        };
        let second = std::time::Duration::from_secs(1);
        assert_eq!(refresh("{}"), None);
        assert_eq!(refresh(r#"{"status_line_refresh_ms":0}"#), Some(second));
        assert_eq!(refresh(r#"{"status_line_refresh_ms":999}"#), Some(second));
        assert_eq!(refresh(r#"{"status_line_refresh_ms":1000}"#), Some(second));
        assert_eq!(
            refresh(r#"{"status_line_refresh_ms":30000}"#),
            Some(std::time::Duration::from_secs(30))
        );
        for bad in ["\"soon\"", "-5", "1.5", "true", "[1]"] {
            assert_eq!(
                refresh(&format!(r#"{{"status_line_refresh_ms":{bad}}}"#)),
                None,
                "{bad}"
            );
        }
    }

    #[test]
    fn usage_percentage_wording_defaults_to_left_and_accepts_used() {
        assert_eq!(DisplayConfig::default().usage_display, "left");

        let used: DisplayConfig =
            serde_json::from_str(r#"{"usage_display":"used"}"#).expect("display config");
        assert!(used.usage_display_used());
    }
}
