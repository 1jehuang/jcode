use serde::{Deserialize, Serialize};

/// Prompt-cache warming policy for providers with explicit cache TTLs (Anthropic).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AnthropicCacheWarmingMode {
    /// Disable active prompt-cache warming.
    Off,
    /// Warm only while an active turn is running (for long tool waits).
    Streaming,
    /// Warm during active tool waits and across idle gaps up to the idle budget.
    #[default]
    Idle,
}

impl AnthropicCacheWarmingMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "disabled" | "false" | "0" => Some(Self::Off),
            "streaming" | "active" => Some(Self::Streaming),
            "idle" | "auto" | "on" | "true" | "1" => Some(Self::Idle),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Streaming => "streaming",
            Self::Idle => "idle",
        }
    }
}
