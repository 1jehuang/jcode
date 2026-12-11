use serde::{Deserialize, Serialize};

/// The credential a dual-auth provider (Anthropic / OpenAI) will actually use
/// for the next request. This is the authoritative billing identity: `Oauth`
/// means subscription usage, `ApiKey` means cost-based usage. It is resolved
/// once, server-side, from the provider's live credential mode and shipped to
/// remote clients so they never have to re-derive it from a provider name.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ResolvedCredential {
    /// OAuth / subscription login (Claude subscription, Codex login, ...).
    Oauth,
    /// Direct provider API key (cost-based billing).
    ApiKey,
}

impl ResolvedCredential {
    /// Human-readable label used by header/auth surfaces.
    pub fn auth_method_label(self) -> &'static str {
        match self {
            Self::Oauth => "OAuth",
            Self::ApiKey => "API key",
        }
    }

    /// True when requests bill against a subscription (OAuth) rather than a
    /// metered API key.
    pub fn is_subscription(self) -> bool {
        matches!(self, Self::Oauth)
    }
}

/// Outcome of a zero-output prompt-cache warm request (`max_tokens: 0`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptCacheWarmUsage {
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub cache_creation_input_tokens: u64,
    pub cache_creation_5m_tokens: Option<u64>,
    pub cache_creation_1h_tokens: Option<u64>,
    pub service_tier: Option<String>,
    pub account_label: Option<String>,
}

/// Outcome of attempting to warm a provider's prompt cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptCacheWarmOutcome {
    /// Warm request succeeded and returned usage counters.
    Warmed(PromptCacheWarmUsage),
    /// Provider or current request configuration does not support zero-output warming.
    Unsupported(&'static str),
    /// Retryable transient failure (408/429/5xx/network).
    RetryableError {
        status: Option<u16>,
        message: String,
    },
    /// Non-retryable failure (400/401/403/etc.); caller should stop warming this entry.
    FatalError {
        status: Option<u16>,
        message: String,
    },
}
