//! Identity evidence for a saved OAuth account, independent of its display label.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountPin {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_id: Option<String>,
}

impl AccountPin {
    pub fn new(label: impl Into<String>, identity: Option<String>) -> Self {
        Self {
            label: label.into(),
            identity,
            record_id: None,
        }
    }
}

/// A raw runtime preserves its legacy selector until a window makes an explicit choice.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AccountScope {
    #[default]
    Legacy,
    Default,
    Pinned(AccountPin),
}

impl AccountScope {
    pub fn from_pin(pin: Option<AccountPin>) -> Self {
        match pin {
            Some(pin) => Self::Pinned(pin),
            None => Self::Default,
        }
    }

    pub fn pin(&self) -> Option<&AccountPin> {
        match self {
            Self::Pinned(pin) => Some(pin),
            Self::Legacy | Self::Default => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccountProviderKind {
    Claude,
    #[serde(rename = "openai")]
    OpenAi,
}

impl AccountProviderKind {
    pub const ALL: [Self; 2] = [Self::Claude, Self::OpenAi];

    pub fn key(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::OpenAi => "openai",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        match key.trim().to_ascii_lowercase().as_str() {
            "claude" | "anthropic" => Some(Self::Claude),
            "openai" | "codex" => Some(Self::OpenAi),
            _ => None,
        }
    }

    pub fn matches_provider(self, name: &str) -> bool {
        Self::from_key(name) == Some(self)
    }
}
