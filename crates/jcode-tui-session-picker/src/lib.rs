#![deny(unsafe_code)]
use chrono::{DateTime, Utc};
use jcode_message_types::ToolCall;
use jcode_session_types::SessionStatus;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SessionSource {
    Jcode,
    ClaudeCode,
    Codex,
    Pi,
    OpenCode,
    Cursor,
}

impl SessionSource {
    pub fn badge(self) -> Option<&'static str> {
        match self {
            Self::Jcode => None,
            Self::ClaudeCode => Some("🧵 Claude Code"),
            Self::Codex => Some("🧠 Codex"),
            Self::Pi => Some("π Pi"),
            Self::OpenCode => Some("◌ OpenCode"),
            Self::Cursor => Some("▮ Cursor"),
        }
    }
}

// `ResumeTarget` is pure data and now lives in `jcode-session-types` so the
// foundation/import layer can use it without depending on this UI crate. It is
// re-exported here so existing `jcode_tui_session_picker::ResumeTarget` paths
// keep working.
pub use jcode_session_types::ResumeTarget;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SessionFilterMode {
    All,
    /// Flat view of every session sorted strictly by last activity, newest
    /// first: no current-dir pinning, no headers, no running-state triage.
    /// Backs the "latest" sort so users get an undecorated recency list.
    Latest,
    /// Sessions whose working directory matches the directory `/resume` was
    /// opened from.
    CurrentDir,
    CatchUp,
    Saved,
    /// Sessions owned by a remote cloud host.
    Cloud,
    /// Sessions with a live process right now (from the active-pid registry),
    /// annotated with whether each is still streaming a response or is ready
    /// for input. Backs the opt-in "active sessions manager" view.
    Active,
    /// Sessions whose live process is streaming a response right now: the
    /// "working" subset of the Active view (a live-but-idle session is ready
    /// for input, not working).
    Working,
    ClaudeCode,
    Codex,
    Pi,
    OpenCode,
    Cursor,
    /// External CLI transcripts (Codex and/or Claude Code) shown together.
    /// Used by the first-run onboarding "continue where you left off" picker so
    /// it surfaces every external CLI the user is logged into, not just one.
    ExternalClis,
}

impl SessionFilterMode {
    pub fn next(self) -> Self {
        match self {
            Self::All => Self::Cloud,
            Self::Cloud => Self::Latest,
            Self::Latest => Self::CurrentDir,
            Self::CurrentDir => Self::CatchUp,
            Self::CatchUp => Self::Saved,
            Self::Saved => Self::Active,
            Self::Active => Self::Working,
            Self::Working => Self::ClaudeCode,
            Self::ClaudeCode => Self::Codex,
            Self::Codex => Self::Pi,
            Self::Pi => Self::OpenCode,
            Self::OpenCode => Self::Cursor,
            Self::Cursor => Self::All,
            // ExternalClis is an onboarding-only composite filter, not part of
            // the user-facing cycle; treat it as a no-op anchor.
            Self::ExternalClis => Self::All,
        }
    }

    pub fn previous(self) -> Self {
        match self {
            Self::All => Self::Cursor,
            Self::Cloud => Self::All,
            Self::Latest => Self::Cloud,
            Self::CurrentDir => Self::Latest,
            Self::CatchUp => Self::CurrentDir,
            Self::Saved => Self::CatchUp,
            Self::Active => Self::Saved,
            Self::Working => Self::Active,
            Self::ClaudeCode => Self::Working,
            Self::Codex => Self::ClaudeCode,
            Self::Pi => Self::Codex,
            Self::OpenCode => Self::Pi,
            Self::Cursor => Self::OpenCode,
            Self::ExternalClis => Self::All,
        }
    }

    pub fn label(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            Self::Latest => Some("🕐 latest"),
            Self::CurrentDir => Some("📁 current dir"),
            Self::CatchUp => Some("⏭ catch up"),
            Self::Saved => Some("📌 saved"),
            Self::Cloud => Some("☁ cloud"),
            Self::Active => Some("⚡ active"),
            Self::Working => Some("⚙ working"),
            Self::ClaudeCode => Some("🧵 Claude Code"),
            Self::Codex => Some("🧠 Codex"),
            Self::Pi => Some("π Pi"),
            Self::OpenCode => Some("◌ OpenCode"),
            Self::Cursor => Some("▮ Cursor"),
            Self::ExternalClis => Some("🧠 Codex + 🧵 Claude Code + π Pi + ◌ OpenCode + ▮ Cursor"),
        }
    }
}

/// Session info for display in the interactive session picker.
#[derive(Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SessionInfo {
    pub id: String,
    pub parent_id: Option<String>,
    pub short_name: String,
    pub icon: String,
    pub title: String,
    pub message_count: usize,
    pub user_message_count: usize,
    pub assistant_message_count: usize,
    pub created_at: DateTime<Utc>,
    pub last_message_time: DateTime<Utc>,
    pub last_active_at: Option<DateTime<Utc>>,
    pub working_dir: Option<String>,
    pub model: Option<String>,
    pub provider_key: Option<String>,
    pub is_canary: bool,
    pub is_debug: bool,
    pub saved: bool,
    pub save_label: Option<String>,
    pub status: SessionStatus,
    /// Persisted todo statuses for local Jcode sessions, in todo order.
    #[cfg_attr(feature = "serde", serde(default))]
    pub todo_statuses: Vec<String>,
    pub needs_catchup: bool,
    pub estimated_tokens: usize,
    /// First visible user prompt in the session, shown in compact list rows.
    pub first_user_prompt: Option<String>,
    /// Persisted todo-plan user intention for local Jcode sessions, used by picker search.
    #[cfg_attr(feature = "serde", serde(default))]
    pub user_intention: Option<String>,
    pub messages_preview: Vec<PreviewMessage>,
    /// Lowercased searchable text used by picker filtering.
    pub search_index: String,
    /// Server name this session belongs to (if running).
    pub server_name: Option<String>,
    /// Server icon.
    pub server_icon: Option<String>,
    /// Human/session source classification shown in the UI.
    pub source: SessionSource,
    /// How this entry should be resumed when selected.
    pub resume_target: ResumeTarget,
    /// Backing external transcript/storage path when available.
    pub external_path: Option<String>,
}

/// A group of sessions under a server.
#[derive(Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ServerGroup {
    pub name: String,
    pub icon: String,
    pub version: String,
    pub git_hash: String,
    pub is_running: bool,
    pub sessions: Vec<SessionInfo>,
}

#[derive(Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PreviewMessage {
    pub role: String,
    pub content: String,
    pub tool_calls: Vec<String>,
    pub tool_data: Option<ToolCall>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub duration_secs: Option<f32>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub title: Option<String>,
    pub timestamp: Option<DateTime<Utc>>,
}

/// An item in the picker list, either a server/header row or a session row.
#[derive(Clone)]
pub enum PickerItem {
    ServerHeader {
        name: String,
        icon: String,
        version: String,
        session_count: usize,
    },
    Session,
    OrphanHeader {
        session_count: usize,
    },
    SavedHeader {
        session_count: usize,
    },
    /// Sessions whose working directory matches the directory the picker was
    /// opened from, pinned to the top of the All view so the user's current
    /// project is immediately visible.
    CurrentDirHeader {
        label: String,
        session_count: usize,
    },
}

pub fn session_is_claude_code(source: SessionSource, id: &str) -> bool {
    source == SessionSource::ClaudeCode || id.starts_with("imported_cc_")
}

pub fn session_is_codex(source: SessionSource, model: Option<&str>) -> bool {
    if source == SessionSource::Codex {
        return true;
    }
    model
        .map(|model| model.to_ascii_lowercase().contains("codex"))
        .unwrap_or(false)
}

pub fn session_is_pi(
    source: SessionSource,
    provider_key: Option<&str>,
    model: Option<&str>,
) -> bool {
    if source == SessionSource::Pi {
        return true;
    }
    let provider_matches = provider_key
        .map(|key| {
            let key = key.to_ascii_lowercase();
            key == "pi" || key.starts_with("pi-")
        })
        .unwrap_or(false);
    let model_matches = model
        .map(|model| {
            let model = model.to_ascii_lowercase();
            model == "pi"
                || model.starts_with("pi-")
                || model.starts_with("pi/")
                || model.contains("/pi-")
        })
        .unwrap_or(false);
    provider_matches || model_matches
}

pub fn session_is_open_code(source: SessionSource, provider_key: Option<&str>) -> bool {
    if source == SessionSource::OpenCode {
        return true;
    }
    provider_key
        .map(|key| {
            let key = key.to_ascii_lowercase();
            key == "opencode" || key == "opencode-go" || key.contains("opencode")
        })
        .unwrap_or(false)
}

pub fn session_is_cursor(source: SessionSource, provider_key: Option<&str>) -> bool {
    if source == SessionSource::Cursor {
        return true;
    }
    provider_key
        .map(|key| {
            let key = key.to_ascii_lowercase();
            key == "cursor" || key == "cursor-agent"
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_cycle_puts_cloud_immediately_after_all() {
        let cycle = [
            SessionFilterMode::All,
            SessionFilterMode::Cloud,
            SessionFilterMode::Latest,
            SessionFilterMode::CurrentDir,
            SessionFilterMode::CatchUp,
            SessionFilterMode::Saved,
            SessionFilterMode::Active,
            SessionFilterMode::Working,
            SessionFilterMode::ClaudeCode,
            SessionFilterMode::Codex,
            SessionFilterMode::Pi,
            SessionFilterMode::OpenCode,
            SessionFilterMode::Cursor,
        ];
        for (index, mode) in cycle.iter().copied().enumerate() {
            let next = cycle[(index + 1) % cycle.len()];
            assert_eq!(mode.next(), next);
            assert_eq!(next.previous(), mode);
        }
        assert_eq!(SessionFilterMode::Cloud.label(), Some("☁ cloud"));
    }

    #[test]
    #[cfg(feature = "serde")]
    fn session_filter_mode_round_trips_through_serde() {
        // The enum is serde-derived behind a feature flag that jcode-tui
        // always enables. Nothing persists it today, but the wire shape is
        // externally visible (`"All" | "Latest" | ...`), so pin the variant
        // names: renaming or reordering must stay a deliberate act.
        let modes = [
            SessionFilterMode::All,
            SessionFilterMode::Latest,
            SessionFilterMode::CurrentDir,
            SessionFilterMode::CatchUp,
            SessionFilterMode::Saved,
            SessionFilterMode::Active,
            SessionFilterMode::Cursor,
        ];
        for mode in modes {
            let json = serde_json::to_string(&mode).expect("serialize mode");
            let back: SessionFilterMode = serde_json::from_str(&json).expect("deserialize mode");
            assert_eq!(back, mode);
        }
        assert_eq!(
            serde_json::to_string(&SessionFilterMode::Latest).expect("serialize"),
            "\"Latest\""
        );
    }

    #[test]
    fn resume_target_stable_id_uses_durable_identifier() {
        let target = ResumeTarget::CodexSession {
            session_id: "abc".into(),
            session_path: "/tmp/session.json".into(),
        };
        assert_eq!(target.stable_id(), "abc");

        let target = ResumeTarget::PiSession {
            session_path: "/tmp/pi.jsonl".into(),
        };
        assert_eq!(target.stable_id(), "/tmp/pi.jsonl");
    }

    #[test]
    fn source_predicates_cover_provider_and_model_fallbacks() {
        assert!(session_is_claude_code(
            SessionSource::Jcode,
            "imported_cc_123"
        ));
        assert!(session_is_codex(
            SessionSource::Jcode,
            Some("openai/codex-mini")
        ));
        assert!(session_is_pi(SessionSource::Jcode, Some("pi-main"), None));
        assert!(session_is_pi(
            SessionSource::Jcode,
            None,
            Some("vendor/pi-fast")
        ));
        assert!(session_is_open_code(
            SessionSource::Jcode,
            Some("opencode-go")
        ));
    }
}
