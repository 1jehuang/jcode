//! Lightweight sidecar client for fast, cheap model calls.
//!
//! Used for memory relevance verification and other quick tasks that don't
//! need the full Agent SDK infrastructure.
//!
//! Automatically selects the best available backend:
//! - OpenAI (gpt-5.6-luna, reasoning=none) if Codex credentials are available
//! - Claude (claude-haiku-4-5-20241022) if Claude credentials are available

use crate::auth;
use anyhow::{Context, Result};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::Arc;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use effort::normalized_memory_effort;

/// Fast/cheap OpenAI model used when Codex credentials are available.
pub const SIDECAR_OPENAI_MODEL: &str = "gpt-5.6-luna";
const SIDECAR_OPENAI_REASONING: &str = "none";
const SIDECAR_OPENAI_OAUTH_FALLBACK_MODEL: &str = "gpt-5.4";
const SIDECAR_OPENAI_OAUTH_FALLBACK_REASONING: &str = "low";

/// Fast/cheap Claude model used when only Claude credentials are available.
const SIDECAR_CLAUDE_MODEL: &str = "claude-haiku-4-5-20251001";

/// OpenAI Responses API
const OPENAI_API_BASE: &str = "https://api.openai.com/v1";
const CHATGPT_API_BASE: &str = "https://chatgpt.com/backend-api/codex";
const OPENAI_RESPONSES_PATH: &str = "responses";
/// See `ORIGINATOR` in jcode-provider-openai-runtime: Jcode identifies itself.
const OPENAI_ORIGINATOR: &str = "jcode";

/// Claude Messages API endpoint (with beta=true for OAuth)
const CLAUDE_API_URL: &str = "https://api.anthropic.com/v1/messages?beta=true";

/// Claude Messages API endpoint for direct API-key access (no OAuth beta flag).
const CLAUDE_API_KEY_URL: &str = "https://api.anthropic.com/v1/messages";

/// Beta headers required for OAuth. No `claude-code-*` beta, see
/// `ANTHROPIC_OAUTH_BETA_HEADERS` in jcode-provider-core.
const OAUTH_BETA_HEADERS: &str = "oauth-2025-04-20";

/// Billing attribution block that Claude subscription (OAuth) requests need.
/// Anthropic strips it before the model sees it. No identity sentence is sent,
/// see `OAUTH_BILLING_HEADER` in jcode-provider-anthropic.
const CLAUDE_OAUTH_BILLING_BLOCK: &str =
    "x-anthropic-billing-header: cc_version=2.1.280; cc_entrypoint=sdk-cli; cch=33f85;";

/// Maximum tokens for sidecar responses (keep small for speed/cost)
const DEFAULT_MAX_TOKENS: u32 = 1024;
const CLAUDE_MIN_THINKING_BUDGET: u32 = 1_024;
const CLAUDE_THINKING_ANSWER_HEADROOM: u32 = 2_048;
const LLM_BACKEND_AVAILABLE_CACHE_TTL: Duration = Duration::from_secs(5);
const MEMORY_SIDECAR_DORMANT_CACHE_TTL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy)]
struct LlmBackendAvailabilityCache {
    checked_at: Instant,
    available: bool,
}

#[derive(Debug, Clone, Copy)]
struct MemorySidecarDormantCache {
    checked_at: Instant,
    dormant: bool,
}

static LLM_BACKEND_AVAILABLE_CACHE: LazyLock<Mutex<Option<LlmBackendAvailabilityCache>>> =
    LazyLock::new(|| Mutex::new(None));

static MEMORY_SIDECAR_DORMANT_CACHE: LazyLock<Mutex<Option<MemorySidecarDormantCache>>> =
    LazyLock::new(|| Mutex::new(None));

/// Clear the [`Sidecar::llm_backend_available`] TTL caches. Tests use this so
/// each case observes the current config instead of a stale 5s answer.
#[cfg(test)]
pub(crate) fn clear_llm_backend_available_cache_for_tests() {
    *LLM_BACKEND_AVAILABLE_CACHE.lock().unwrap() = None;
    *MEMORY_SIDECAR_DORMANT_CACHE.lock().unwrap() = None;
}

/// Drop the dormant-decision cache. The TTL answers "has anything been marked
/// in the last 5s"; a fresh write (Alt+M persistence) must be visible right
/// away, so the writer invalidates instead of waiting out the TTL.
pub(crate) fn invalidate_memory_sidecar_dormant_cache() {
    if let Ok(mut cache) = MEMORY_SIDECAR_DORMANT_CACHE.lock() {
        *cache = None;
    }
}

/// Whether retrying a failed sidecar request can reasonably succeed without a
/// configuration or credential change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidecarErrorKind {
    Transient,
    Permanent,
}

#[derive(Debug)]
struct SidecarHttpError {
    provider: &'static str,
    status: StatusCode,
    body: String,
}

impl fmt::Display for SidecarHttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} API error ({}): {}",
            self.provider, self.status, self.body
        )
    }
}

impl std::error::Error for SidecarHttpError {}

/// Classify a sidecar failure for retry policy. HTTP client/auth/request errors
/// are permanent; throttling, server failures, and transport failures are
/// transient. Unknown provider errors retain the conservative retry behavior.
pub fn classify_error(error: &anyhow::Error) -> SidecarErrorKind {
    if let Some(error) = error.downcast_ref::<SidecarHttpError>() {
        return classify_http_status(error.status);
    }
    for cause in error.chain() {
        if let Some(error) = cause.downcast_ref::<reqwest::Error>() {
            if let Some(status) = error.status() {
                return classify_http_status(status);
            }
            return SidecarErrorKind::Transient;
        }
    }

    // Provider-backed sidecars may not expose a typed HTTP error yet.
    let message = error.to_string().to_ascii_lowercase();
    if [
        "400",
        "401",
        "403",
        "404",
        "bad request",
        "unauthorized",
        "forbidden",
        "not_found_error",
    ]
    .iter()
    .any(|needle| message.contains(needle))
    {
        SidecarErrorKind::Permanent
    } else {
        SidecarErrorKind::Transient
    }
}

fn classify_http_status(status: StatusCode) -> SidecarErrorKind {
    if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
        SidecarErrorKind::Transient
    } else if status.is_client_error() {
        SidecarErrorKind::Permanent
    } else {
        SidecarErrorKind::Transient
    }
}

/// Which backend the sidecar is using
#[derive(Debug, Clone, Copy, PartialEq)]
enum SidecarBackend {
    OpenAI,
    Claude,
    /// Dispatch through the live agent provider (`crate::provider::active_provider_fork`).
    /// Used when neither OpenAI nor Claude OAuth credentials are present but the
    /// user is running on another provider (Copilot, Antigravity, Gemini,
    /// Cursor, Bedrock, OpenRouter). This is what makes the memory sidecar work
    /// on ALL providers instead of only the two with dedicated HTTP clients.
    Provider,
}

/// What memory-sidecar model resolution produced. Dormancy is an explicit
/// resolution outcome, not an inferred string sentinel: an empty model can
/// never silently misclassify an active selection as dormant (or vice versa).
#[derive(Debug)]
enum MemorySidecarSelection {
    /// A backend and model were selected; dispatch completions as usual.
    Active {
        backend: SidecarBackend,
        model: String,
        provider_model_override: Option<String>,
        /// Whether `backend` came from an explicit `memory_sidecar_backend`
        /// (or auto-resolution honoring a marked model) rather than a bare
        /// auto-selection default. Explicit choices keep retries in-band.
        forced_backend: bool,
    },
    /// `memory_sidecar_fallback = "none"` with no model marked at any level:
    /// the memory system must treat the sidecar as unavailable.
    Dormant,
}

/// Lightweight client for fast sidecar calls
#[derive(Clone)]
pub struct Sidecar {
    client: reqwest::Client,
    model: String,
    max_tokens: u32,
    backend: SidecarBackend,
    /// Provider snapshot selected with the model. Keeping the fork here avoids
    /// re-resolving a mutable global provider between sidecar construction and
    /// dispatch, which can lose an OpenAI-compatible profile and fall back to
    /// the OpenRouter default model.
    provider: Option<Arc<dyn crate::provider::Provider>>,
    /// Optional explicit reasoning effort override (OpenAI Responses API).
    /// When `Some`, this effort is always sent; when `None`, the default
    /// per-model behavior applies. Used by the memory benchmark to pin
    /// GPT-5.5 with no thinking.
    reasoning_override: Option<String>,
    /// When the backend is `Provider`, this holds the user-configured
    /// `memory_model` so that `complete_via_provider` can call `set_model`
    /// on the forked provider before `complete_simple`. `None` means no
    /// explicit override (use the provider's own default model).
    provider_model_override: Option<String>,
    /// When `true`, resolution explicitly produced a dormant sidecar:
    /// `memory_sidecar_fallback = "none"` and no model was marked at any
    /// level (session, config, or persisted TUI marker). `complete` calls
    /// return an error. Set only by the `MemorySidecarSelection::Dormant`
    /// resolution outcome, never inferred from an empty model string.
    dormant: bool,
    /// When `true`, the backend came from an explicit
    /// `memory_sidecar_backend` choice (not auto-selection). The retry path
    /// uses this to keep retries inside the chosen backend instead of crossing
    /// to another one. (Greptile 4307810523)
    forced_backend: bool,
}

#[path = "sidecar/effort.rs"]
mod effort;
mod route_restore;

impl Sidecar {
    /// Create a new sidecar client, auto-selecting the best available backend.
    /// Prefers OpenAI (GPT-5.6 Luna with no reasoning) if creds exist, falls back to Claude.
    pub fn new() -> Self {
        let cfg = &crate::config::config().agents;
        let configured_model = cfg.memory_model.clone();
        let configured_backend = cfg.memory_sidecar_backend.clone();
        Self::with_session_memory_model(configured_model, configured_backend, None)
    }

    /// Create a sidecar with a session-level memory model override.
    ///
    /// Model resolution priority:
    /// 1. `session_memory_model` (marked via TUI model picker, persisted in Session)
    /// 2. `configured_model` (from config `memory_model` or env `JCODE_MEMORY_MODEL`)
    /// 3. Fallback based on `memory_sidecar_fallback` config:
    ///    - `"openai_claude"` (default): try OpenAI, then Claude, then active provider
    ///    - `"provider"`: use the active provider's current model
    ///    - `"none"`: return a dormant sidecar (no model)
    ///
    /// The fallback only applies when NO model is marked. An explicit
    /// `memory_sidecar_backend`, `memory_model`, or session-level marker wins
    /// even when the fallback is `"none"`.
    pub fn with_session_memory_model(
        configured_model: Option<String>,
        configured_backend: Option<String>,
        session_memory_model: Option<String>,
    ) -> Self {
        Self::with_session_memory_model_routed(
            configured_model,
            configured_backend,
            session_memory_model,
            None,
        )
    }

    /// Resolution plus the session's route for `provider`-backend forks. (Greptile 4835853556)
    pub fn with_session_memory_model_routed(
        configured_model: Option<String>,
        configured_backend: Option<String>,
        session_memory_model: Option<String>,
        session_route: Option<(&str, &str)>,
    ) -> Self {
        let selection = Self::resolve_memory_sidecar_selection(
            configured_model,
            configured_backend,
            session_memory_model,
        );
        Self::from_selection(selection, session_route)
    }

    /// Resolve the memory-sidecar selection for the given model inputs.
    /// Split out from [`Sidecar::with_session_memory_model`] so
    /// [`Sidecar::memory_sidecar_dormant`] answers the same question without
    /// building a client: does any level (session > config > persisted TUI
    /// marker) or explicit backend make a memory sidecar available, even when
    /// `memory_sidecar_fallback = "none"`?
    fn resolve_memory_sidecar_selection(
        configured_model: Option<String>,
        configured_backend: Option<String>,
        session_memory_model: Option<String>,
    ) -> MemorySidecarSelection {
        // Session-level override wins over config-level.
        let effective_model = session_memory_model
            .filter(|m| !m.is_empty())
            .or_else(|| configured_model.filter(|m| !m.is_empty()));
        match configured_backend.as_deref().map(str::trim) {
            Some("provider") => {
                // Force dispatch through the active agent provider. When
                // a memory model is set (session or config), we pass it to
                // the forked provider via set_model. When unset, the
                // provider keeps its own default model.
                let override_model = effective_model.map(String::from);
                let model = override_model.clone().unwrap_or_else(|| {
                    crate::provider::active_provider_fork()
                        .map(|p| p.model())
                        .unwrap_or_else(|| "provider".to_string())
                });
                MemorySidecarSelection::Active {
                    backend: SidecarBackend::Provider,
                    model,
                    provider_model_override: override_model,
                    forced_backend: true,
                }
            }
            Some("openai") => MemorySidecarSelection::Active {
                backend: SidecarBackend::OpenAI,
                model: effective_model.unwrap_or_else(|| SIDECAR_OPENAI_MODEL.to_string()),
                provider_model_override: None,
                forced_backend: true,
            },
            Some("claude") => MemorySidecarSelection::Active {
                backend: SidecarBackend::Claude,
                model: effective_model.unwrap_or_else(|| SIDECAR_CLAUDE_MODEL.to_string()),
                provider_model_override: None,
                forced_backend: true,
            },
            _ => {
                // "auto" or unset: use the effective memory model if set to
                // route to the right backend. If no model is set, apply the
                // fallback setting.
                if let Some(model) = effective_model {
                    match crate::provider::provider_for_model(&model) {
                        Some("openai") => MemorySidecarSelection::Active {
                            backend: SidecarBackend::OpenAI,
                            model,
                            provider_model_override: None,
                            forced_backend: true,
                        },
                        Some("claude") => MemorySidecarSelection::Active {
                            backend: SidecarBackend::Claude,
                            model,
                            provider_model_override: None,
                            forced_backend: true,
                        },
                        _ => {
                            // Unknown model: route through the active provider.
                            MemorySidecarSelection::Active {
                                backend: SidecarBackend::Provider,
                                model: model.clone(),
                                provider_model_override: Some(model),
                                forced_backend: true,
                            }
                        }
                    }
                } else {
                    // No memory model set at any level. Apply the fallback.
                    let fallback = crate::config::config()
                        .agents
                        .memory_sidecar_fallback
                        .trim()
                        .to_ascii_lowercase();
                    match fallback.as_str() {
                        "provider" => {
                            let model = crate::provider::active_provider_fork()
                                .map(|p| p.model())
                                .unwrap_or_else(|| "provider".to_string());
                            MemorySidecarSelection::Active {
                                backend: SidecarBackend::Provider,
                                model,
                                provider_model_override: None,
                                forced_backend: true,
                            }
                        }
                        "none" => MemorySidecarSelection::Dormant,
                        _ => {
                            // "openai_claude" or unset: legacy auto-select.
                            let (b, m, _) = Self::auto_select_backend();
                            MemorySidecarSelection::Active {
                                backend: b,
                                model: m,
                                provider_model_override: None,
                                forced_backend: false,
                            }
                        }
                    }
                }
            }
        }
    }

    /// Build the client from an explicit resolution outcome. (Greptile 4835853556)
    fn from_selection(
        selection: MemorySidecarSelection,
        session_route: Option<(&str, &str)>,
    ) -> Self {
        let (backend, model, provider_model_override, dormant, forced_backend) = match selection {
            MemorySidecarSelection::Active {
                backend,
                model,
                provider_model_override,
                forced_backend,
            } => (
                backend,
                model,
                provider_model_override,
                false,
                forced_backend,
            ),
            MemorySidecarSelection::Dormant => {
                (SidecarBackend::Provider, String::new(), None, true, false)
            }
        };

        // Fork the active provider for Provider-backend dispatch. The fork is
        // snapshotted here so the sidecar keeps a stable provider even if the
        // global active provider is swapped between construction and dispatch.
        // Check the backend first: fork refreshes catalogs and reapplies the
        // model, so OpenAI/Claude/dormant sidecars must not pay for a fork
        // they would only discard. (Greptile 4885794358)
        let provider = if backend == SidecarBackend::Provider && !dormant {
            Self::fork_with_session_route(session_route)
        } else {
            None
        };

        // `agents.memory_effort` pins the reasoning effort across every
        // backend: on the provider fork (independent of the main agent per
        // the `Provider::fork` contract, so the user's live session effort is
        // never disturbed), on the OpenAI sidecar path via
        // `reasoning_override`, and on the Claude path where the thinking
        // budget is derived from it per request (see `claude_reasoning_parts`).
        // Provider-specific effort IDs stay intact until the selected
        // transport validates them.
        let configured_effort =
            normalized_memory_effort(crate::config::config().agents.memory_effort.clone());
        let provider = provider.inspect(|fork| {
            // The fork is independent of the main agent (per the Provider
            // fork contract), so pinning `agents.memory_effort` on it
            // never disturbs the user's live session effort. Providers
            // without an effort knob reject; keep their default.
            if let Some(effort) = configured_effort.as_deref()
                && let Err(err) = fork.set_reasoning_effort(effort)
            {
                crate::logging::warn(&format!(
                    "Ignoring memory effort '{effort}' for provider sidecar: {err}"
                ));
            }
        });

        crate::logging::debug(&format!(
            "Sidecar backend selected: {} (model: {}, dormant: {})",
            match backend {
                SidecarBackend::OpenAI => "openai",
                SidecarBackend::Claude => "claude",
                SidecarBackend::Provider => "provider",
            },
            model,
            dormant
        ));

        Self {
            client: crate::provider::shared_http_client(),
            model,
            max_tokens: DEFAULT_MAX_TOKENS,
            backend,
            provider,
            reasoning_override: configured_effort,
            provider_model_override,
            dormant,
            forced_backend,
        }
    }

    /// Compatibility wrapper for existing tests that called the old
    /// `with_configured_model`. Delegates to `with_session_memory_model`
    /// with no session-level override.
    #[cfg(test)]
    fn with_configured_model(
        configured_model: Option<String>,
        configured_backend: Option<String>,
    ) -> Self {
        Self::with_session_memory_model(configured_model, configured_backend, None)
    }

    /// Pick the best available sidecar backend.
    ///
    /// Preference order:
    /// 1. OpenAI GPT-5.6 Luna at reasoning=none if Codex creds exist.
    /// 2. Claude haiku (dedicated fast/cheap OAuth path) if Claude creds exist.
    /// 3. The live agent provider (works for EVERY provider jcode supports:
    ///    Copilot, Antigravity, Gemini, Cursor, Bedrock, OpenRouter, and even
    ///    OpenAI/Claude API-key setups), dispatched via `complete_simple`.
    ///
    /// Only when no provider is registered at all do we fall back to Claude,
    /// which then fails on use with a clear credentials error.
    fn auto_select_backend() -> (
        SidecarBackend,
        String,
        Option<Arc<dyn crate::provider::Provider>>,
    ) {
        if auth::codex::load_credentials().is_ok() {
            (
                SidecarBackend::OpenAI,
                SIDECAR_OPENAI_MODEL.to_string(),
                None,
            )
        } else if auth::claude::load_credentials().is_ok() {
            (
                SidecarBackend::Claude,
                SIDECAR_CLAUDE_MODEL.to_string(),
                None,
            )
        } else if let Some(provider) = crate::provider::active_provider_fork() {
            // Dispatch through whatever provider the user is running on. The
            // model string is informational here; the provider already has the
            // user's selected model and routes accordingly.
            (SidecarBackend::Provider, provider.model(), Some(provider))
        } else {
            // No credentials and no live provider: default to Claude so the
            // eventual error message is actionable.
            (
                SidecarBackend::Claude,
                SIDECAR_CLAUDE_MODEL.to_string(),
                None,
            )
        }
    }

    /// Whether a usable LLM backend is actually reachable for the sidecar right
    /// now. Unlike [`Sidecar::auto_select_backend`] this does NOT fall back to a
    /// Claude placeholder when nothing is logged in: it returns `true` only when
    /// real Codex/Claude credentials exist or a live agent provider is
    /// registered.
    ///
    /// Cached briefly so repeated memory activity checks do not re-read
    /// credentials or fork the active provider on every call. The short TTL keeps
    /// login/provider changes visible without requiring a restart.
    ///
    /// `memory_sidecar_fallback = "none"` only makes the sidecar unavailable
    /// when NO model or backend is marked anywhere: per the documented
    /// semantics the fallback applies to the unmarked case, so an explicit
    /// `memory_sidecar_backend`, a `memory_model` config value, or the persisted
    /// TUI marker (Alt+M) keeps the sidecar available. The decision reuses the
    /// exact resolution from [`Sidecar::with_session_memory_model`] so the
    /// availability gate can never disagree with the sidecar it gates.
    pub fn llm_backend_available() -> bool {
        if Self::cached_memory_sidecar_dormant_for(None) {
            return false;
        }
        Self::cached_llm_backend_credentials_available()
    }

    /// TTL-cached reachability of any real backend: Codex/Claude credentials
    /// or a live provider. Session-independent, so both availability gates
    /// share one answer.
    fn cached_llm_backend_credentials_available() -> bool {
        let now = Instant::now();
        if let Ok(cache) = LLM_BACKEND_AVAILABLE_CACHE.lock()
            && let Some(cache) = *cache
            && now.duration_since(cache.checked_at) < LLM_BACKEND_AVAILABLE_CACHE_TTL
        {
            return cache.available;
        }

        let available = auth::codex::load_credentials().is_ok()
            || auth::claude::load_credentials().is_ok()
            || crate::provider::active_provider_fork().is_some();

        if let Ok(mut cache) = LLM_BACKEND_AVAILABLE_CACHE.lock() {
            *cache = Some(LlmBackendAvailabilityCache {
                checked_at: now,
                available,
            });
        }

        available
    }

    /// Session-aware availability: same as [`Sidecar::llm_backend_available`]
    /// but a session-level memory choice (the `/agents memory` override or
    /// the session's Alt+M marker) can lift a would-be-dormant configuration.
    /// Callers that already hold the session must use this so the gate and
    /// the sidecar built from that same session agree. (Greptile 4307810523)
    pub fn llm_backend_available_for_session(session: Option<&crate::session::Session>) -> bool {
        if !crate::config::config().agents.memory_sidecar_enabled {
            return false;
        }
        if Self::cached_memory_sidecar_dormant_for(session) {
            return false;
        }
        Self::cached_llm_backend_credentials_available()
    }

    /// TTL-cached dormant decision. The uncached check re-reads config plus
    /// the persisted memory-model marker (disk), which is exactly what the
    /// cache exists to avoid on every availability poll. A session that
    /// carries its own Alt+M marker bypasses the cache: its answer never
    /// touches the persisted marker, and the marker can flip per keystroke
    /// of the toggle.
    fn cached_memory_sidecar_dormant_for(session: Option<&crate::session::Session>) -> bool {
        if session.is_some_and(|session| {
            session
                .memory_model
                .as_deref()
                .is_some_and(|model| !model.trim().is_empty())
        }) {
            return Self::memory_sidecar_dormant_for(session);
        }
        let now = Instant::now();
        if let Ok(cache) = MEMORY_SIDECAR_DORMANT_CACHE.lock()
            && let Some(cache) = *cache
            && now.duration_since(cache.checked_at) < MEMORY_SIDECAR_DORMANT_CACHE_TTL
        {
            return cache.dormant;
        }
        let dormant = Self::memory_sidecar_dormant_for(session);
        if let Ok(mut cache) = MEMORY_SIDECAR_DORMANT_CACHE.lock() {
            *cache = Some(MemorySidecarDormantCache {
                checked_at: now,
                dormant,
            });
        }
        dormant
    }

    /// Whether the current configuration resolves to a dormant sidecar:
    /// `memory_sidecar_fallback = "none"` with no model marked at any level
    /// (config `memory_model`, explicit `memory_sidecar_backend`, or the
    /// persisted TUI marker). Uses the same resolution as sidecar
    /// construction so gate and sidecar can never disagree.
    fn memory_sidecar_dormant_for(session: Option<&crate::session::Session>) -> bool {
        let fallback_is_none = crate::config::config()
            .agents
            .memory_sidecar_fallback
            .trim()
            .eq_ignore_ascii_case("none");
        if !fallback_is_none {
            return false;
        }
        let session_marked = session.and_then(|session| {
            let marker = session
                .memory_model
                .as_deref()
                .filter(|model| !model.trim().is_empty());
            let override_marked = marker.is_none().then(|| {
                session
                    .effective_agent_model(
                        "memory",
                        crate::config::Config::load().agents.memory_model,
                    )
                    .filter(|model| !model.trim().is_empty())
            });
            marker.map(str::to_string).or(override_marked.flatten())
        });
        let cfg = &crate::config::config().agents;
        let selection = Self::resolve_memory_sidecar_selection(
            cfg.memory_model.clone(),
            cfg.memory_sidecar_backend.clone(),
            session_marked.or_else(crate::memory::load_persisted_memory_model),
        );
        matches!(selection, MemorySidecarSelection::Dormant)
    }

    /// Return the currently selected sidecar model name.
    pub fn model_name(&self) -> &str {
        &self.model
    }

    /// Construct a sidecar pinned to a specific Claude model (used by the
    /// memory recall benchmark judge so the relevance labels come from a strong,
    /// fixed model regardless of the user's configured memory model).
    pub fn with_claude_model(model: impl Into<String>) -> Self {
        Self {
            client: crate::provider::shared_http_client(),
            model: model.into(),
            max_tokens: DEFAULT_MAX_TOKENS,
            backend: SidecarBackend::Claude,
            provider: None,
            reasoning_override: None,
            provider_model_override: None,
            dormant: false,
            forced_backend: false,
        }
    }

    /// Construct a sidecar pinned to a specific OpenAI model via Codex/OpenAI
    /// OAuth, with an optional explicit reasoning effort (e.g. "none"/"minimal"
    /// for no-thinking). Used by the memory recall benchmark judge.
    pub fn with_openai_model(model: impl Into<String>, reasoning_effort: Option<String>) -> Self {
        Self {
            client: crate::provider::shared_http_client(),
            model: model.into(),
            max_tokens: DEFAULT_MAX_TOKENS,
            backend: SidecarBackend::OpenAI,
            provider: None,
            reasoning_override: reasoning_effort,
            provider_model_override: None,
            dormant: false,
            forced_backend: false,
        }
    }

    /// Return the currently selected backend label.
    pub fn backend_name(&self) -> &'static str {
        match self.backend {
            SidecarBackend::OpenAI => "openai",
            SidecarBackend::Claude => "claude",
            SidecarBackend::Provider => "provider",
        }
    }

    /// Simple completion - send a prompt, get a response.
    /// Routes to the correct API based on the detected backend.
    pub async fn complete(&self, system: &str, user_message: &str) -> Result<String> {
        if self.dormant {
            anyhow::bail!(
                "Memory sidecar is dormant: memory_sidecar_fallback is \"none\" and no memory model is set"
            );
        }
        match self.backend {
            SidecarBackend::OpenAI => self.complete_openai(system, user_message).await,
            SidecarBackend::Claude => self.complete_claude(system, user_message).await,
            SidecarBackend::Provider => self.complete_via_provider(system, user_message).await,
        }
    }

    /// Whether this sidecar instance is dormant (no model set and fallback is
    /// "none"). When dormant, `complete` returns an error and the memory
    /// system should treat the sidecar as unavailable.
    pub fn is_dormant(&self) -> bool {
        self.dormant
    }

    /// Complete via the live agent provider (`complete_simple`).
    ///
    /// This is the universal path: it works for every provider jcode supports,
    /// because `complete_simple` is a default method on the `Provider` trait that
    /// collects the streamed `TextDelta`s into a single string. The provider was
    /// forked at construction time, so it carries the user's selected model.
    async fn complete_via_provider(&self, system: &str, user_message: &str) -> Result<String> {
        let provider = self.provider.as_ref().context(
            "No active provider registered for sidecar; memory features require a logged-in provider",
        )?;
        // Apply the user's memory_model override if one was configured. If the
        // provider does not support model switching, we log a warning and proceed
        // with the default model rather than failing the sidecar call.
        if let Some(model) = &self.provider_model_override
            && let Err(err) = provider.set_model(model)
        {
            crate::logging::warn(&format!(
                "Sidecar: provider does not support switching to memory_model '{}': {}; using provider default model",
                model, err
            ));
        }
        let (text, usage) = provider
            .complete_simple_with_usage(user_message, system)
            .await
            .inspect_err(|error| {
                crate::telemetry::record_simple_completion_failure_usage(
                    None,
                    crate::telemetry::UsageSource::Sidecar,
                    error,
                );
            })
            .context("Sidecar completion via active provider failed")?;
        crate::telemetry::record_simple_completion_usage(
            None,
            provider.name(),
            &provider.model(),
            crate::telemetry::UsageSource::Sidecar,
            usage,
        );
        Ok(text)
    }

    /// Complete via OpenAI Responses API.
    ///
    /// - Direct API key mode: non-streaming, simple JSON response.
    /// - ChatGPT OAuth mode: streaming SSE (required by chatgpt.com endpoint).
    ///   Prefer codex-spark there too, but fall back to GPT-5.4 with low
    ///   reasoning if spark is unavailable for the current account.
    async fn complete_openai(&self, system: &str, user_message: &str) -> Result<String> {
        let creds = auth::codex::load_credentials()
            .context("Failed to load OpenAI/Codex credentials for sidecar")?;

        let is_chatgpt_mode = !creds.refresh_token.is_empty() || creds.id_token.is_some();
        let base = if is_chatgpt_mode {
            CHATGPT_API_BASE
        } else {
            OPENAI_API_BASE
        };
        let url = format!("{}/{}", base.trim_end_matches('/'), OPENAI_RESPONSES_PATH);

        let (primary_model, resolved_reasoning) =
            resolve_openai_request_model(&self.model, is_chatgpt_mode);
        // An explicit reasoning override (e.g. benchmark judge pinning GPT-5.5
        // to no-thinking) always wins over the per-model default.
        let primary_reasoning: Option<&str> =
            self.reasoning_override.as_deref().or(resolved_reasoning);

        match self
            .complete_openai_with_model(
                &url,
                creds.access_token.as_str(),
                creds.account_id.as_deref(),
                is_chatgpt_mode,
                system,
                user_message,
                primary_model,
                primary_reasoning,
            )
            .await
        {
            Ok(text) => {
                crate::provider::clear_model_unavailable_for_account(primary_model);
                Ok(text)
            }
            Err(OpenAiSidecarError::Api { status, body })
                if is_chatgpt_mode
                    && primary_model == SIDECAR_OPENAI_MODEL
                    && is_openai_model_unavailable(status, &body) =>
            {
                let reason = classify_openai_model_unavailable(status, &body)
                    .unwrap_or_else(|| format!("model denied by OpenAI API (status {})", status));
                crate::provider::record_model_unavailable_for_account(primary_model, &reason);
                crate::logging::info(&format!(
                    "Sidecar fallback: {} unavailable in ChatGPT OAuth mode; retrying {} with reasoning={} ({})",
                    primary_model,
                    SIDECAR_OPENAI_OAUTH_FALLBACK_MODEL,
                    SIDECAR_OPENAI_OAUTH_FALLBACK_REASONING,
                    reason
                ));

                let fallback = self
                    .complete_openai_with_model(
                        &url,
                        creds.access_token.as_str(),
                        creds.account_id.as_deref(),
                        is_chatgpt_mode,
                        system,
                        user_message,
                        SIDECAR_OPENAI_OAUTH_FALLBACK_MODEL,
                        Some(SIDECAR_OPENAI_OAUTH_FALLBACK_REASONING),
                    )
                    .await;

                match fallback {
                    Ok(text) => {
                        crate::provider::clear_model_unavailable_for_account(
                            SIDECAR_OPENAI_OAUTH_FALLBACK_MODEL,
                        );
                        Ok(text)
                    }
                    Err(OpenAiSidecarError::Api { status, body })
                        if is_openai_model_unavailable(status, &body)
                            && auth::claude::load_credentials().is_ok()
                            && !self.forced_backend =>
                    {
                        // Both GPT-5.6 Luna and the gpt-5.4 OAuth
                        // fallback are denied for this ChatGPT account. Rather
                        // than dead-end the sidecar, fall back to Claude haiku
                        // when Claude credentials are available.
                        let reason = classify_openai_model_unavailable(status, &body)
                            .unwrap_or_else(|| {
                                format!("model denied by OpenAI API (status {})", status)
                            });
                        crate::provider::record_model_unavailable_for_account(
                            SIDECAR_OPENAI_OAUTH_FALLBACK_MODEL,
                            &reason,
                        );
                        crate::logging::info(&format!(
                            "Sidecar fallback: {} also unavailable in ChatGPT OAuth mode; falling back to Claude {} ({})",
                            SIDECAR_OPENAI_OAUTH_FALLBACK_MODEL, SIDECAR_CLAUDE_MODEL, reason
                        ));
                        let claude = Self {
                            client: self.client.clone(),
                            model: SIDECAR_CLAUDE_MODEL.to_string(),
                            max_tokens: self.max_tokens,
                            backend: SidecarBackend::Claude,
                            provider: None,
                            reasoning_override: None,
                            provider_model_override: None,
                            dormant: false,
                            forced_backend: false,
                        };
                        claude.complete_claude(system, user_message).await
                    }
                    Err(err) => Err(err.into_anyhow()),
                }
            }
            Err(err) => Err(err.into_anyhow()),
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "OpenAI sidecar call needs endpoint, auth, account, mode, prompts, model, and reasoning effort"
    )]
    async fn complete_openai_with_model(
        &self,
        url: &str,
        access_token: &str,
        account_id: Option<&str>,
        is_chatgpt_mode: bool,
        system: &str,
        user_message: &str,
        model: &str,
        reasoning_effort: Option<&str>,
    ) -> std::result::Result<String, OpenAiSidecarError> {
        let request = build_openai_request(
            model,
            system,
            user_message,
            is_chatgpt_mode,
            reasoning_effort,
        );

        let mut builder = self
            .client
            .post(url)
            .header("Authorization", format!("Bearer {}", access_token))
            .header("Content-Type", "application/json");

        if is_chatgpt_mode {
            builder = builder.header("originator", OPENAI_ORIGINATOR);
            if let Some(account_id) = account_id {
                builder = builder.header("chatgpt-account-id", account_id);
            }
        }

        // RequestBuilder owns the serialized body. Release the duplicate JSON tree
        // before waiting for the response (which can include a long SSE stream).
        let builder = builder.json(&request);
        drop(request);
        let response = builder
            .send()
            .await
            .context("Failed to send request to OpenAI API")
            .map_err(OpenAiSidecarError::other)?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(OpenAiSidecarError::Api { status, body });
        }

        if is_chatgpt_mode {
            collect_openai_sse_text(response, model)
                .await
                .map_err(OpenAiSidecarError::other)
        } else {
            let result: serde_json::Value = response
                .json()
                .await
                .context("Failed to parse OpenAI API response")
                .map_err(OpenAiSidecarError::other)?;
            record_openai_sidecar_usage(model, Some(&result), None);
            extract_openai_response_text(&result).map_err(OpenAiSidecarError::other)
        }
    }

    /// Complete via Claude Messages API
    async fn complete_claude(&self, system: &str, user_message: &str) -> Result<String> {
        // Respect the runtime's pinned Anthropic credential mode. The main agent
        // may be running in API-key mode (`claude-api`), where the org forbids
        // OAuth and Anthropic returns a 403 "OAuth authentication is currently
        // not allowed for this organization." The sidecar previously hardcoded
        // the OAuth path, so memory calls (consensus judge, extraction) failed
        // even though the main agent worked fine on the API key. Mirror the main
        // provider's resolution: use the direct API key when API-key mode is
        // pinned (or when no OAuth credentials exist but a key does), and fall
        // back to the API key if an OAuth request is rejected as forbidden.
        if anthropic_sidecar_prefers_api_key()
            && let Ok(key) = crate::provider::anthropic::load_anthropic_api_key()
        {
            return self
                .complete_claude_api_key(system, user_message, &key)
                .await;
        }

        match self.complete_claude_oauth(system, user_message).await {
            Ok(text) => Ok(text),
            Err(err) if is_anthropic_oauth_forbidden(&err) => {
                match crate::provider::anthropic::load_anthropic_api_key() {
                    Ok(key) => {
                        crate::logging::info(
                            "Sidecar Claude: OAuth forbidden for organization; falling back to API key",
                        );
                        self.complete_claude_api_key(system, user_message, &key)
                            .await
                    }
                    Err(_) => Err(err),
                }
            }
            Err(err) => Err(err),
        }
    }

    /// OAuth (Claude subscription) completion path.
    async fn complete_claude_oauth(&self, system: &str, user_message: &str) -> Result<String> {
        let creds = auth::claude::load_credentials()
            .context("Failed to load Claude credentials for sidecar")?;

        let (thinking, output_config, request_max_tokens) = claude_reasoning_parts(
            &self.model,
            self.reasoning_override.as_deref(),
            self.max_tokens,
        );
        let request = ClaudeMessagesRequest {
            model: &self.model,
            max_tokens: request_max_tokens,
            system: build_claude_system_param(system),
            messages: vec![ClaudeMessage {
                role: "user",
                content: user_message,
            }],
            thinking,
            output_config,
        };

        let builder = crate::provider::anthropic::apply_oauth_attribution_headers(
            self.client
                .post(CLAUDE_API_URL)
                .header("Authorization", format!("Bearer {}", creds.access_token))
                .header(
                    "User-Agent",
                    crate::provider::anthropic::CLAUDE_CLI_USER_AGENT,
                )
                .header("anthropic-version", "2023-06-01")
                .header("anthropic-beta", OAUTH_BETA_HEADERS)
                .header("content-type", "application/json")
                .json(&request),
            &crate::provider::anthropic::new_oauth_request_id(),
        );
        drop(request);
        let response = builder
            .send()
            .await
            .context("Failed to send request to Claude API")?;

        Self::parse_claude_response(response, &self.model).await
    }

    /// Direct API-key completion path (`x-api-key`).
    ///
    /// Unlike the OAuth path this must NOT inject the "You are Claude Code"
    /// identity spoof: that block is only valid for the OAuth/subscription
    /// endpoint and a direct API key talks to the standard Messages API.
    async fn complete_claude_api_key(
        &self,
        system: &str,
        user_message: &str,
        api_key: &str,
    ) -> Result<String> {
        let (thinking, output_config, request_max_tokens) = claude_reasoning_parts(
            &self.model,
            self.reasoning_override.as_deref(),
            self.max_tokens,
        );
        let request = ClaudeMessagesRequest {
            model: &self.model,
            max_tokens: request_max_tokens,
            system: build_claude_api_key_system_param(system),
            messages: vec![ClaudeMessage {
                role: "user",
                content: user_message,
            }],
            thinking,
            output_config,
        };

        // Manual/adaptive thinking needs the interleaved-thinking beta
        // (mirrors the runtime's `anthropic_beta_header_with_thinking`).
        let api_key_betas = if request.thinking.is_some() {
            "prompt-caching-2024-07-31,interleaved-thinking-2025-05-14"
        } else {
            "prompt-caching-2024-07-31"
        };
        let builder = self
            .client
            .post(CLAUDE_API_KEY_URL)
            .header("x-api-key", api_key)
            .header("anthropic-version", "2023-06-01")
            .header("anthropic-beta", api_key_betas)
            .header("content-type", "application/json")
            .json(&request);
        drop(request);
        let response = builder
            .send()
            .await
            .context("Failed to send request to Claude API")?;

        Self::parse_claude_response(response, &self.model).await
    }

    /// Shared response parsing for both Claude credential paths.
    async fn parse_claude_response(response: reqwest::Response, model: &str) -> Result<String> {
        if !response.status().is_success() {
            let status = response.status();
            let error_text = response.text().await.unwrap_or_default();
            return Err(SidecarHttpError {
                provider: "Claude",
                status,
                body: error_text,
            }
            .into());
        }

        let result: ClaudeMessagesResponse = response
            .json()
            .await
            .context("Failed to parse Claude API response")?;

        if let Some(usage) = result.usage.as_ref() {
            crate::telemetry::record_provider_usage_with_model_attribution(
                None,
                "claude",
                model,
                jcode_provider_core::nonempty_response_model(result.model.as_deref()),
                crate::telemetry::UsageSource::Sidecar,
                crate::telemetry::ProviderUsage {
                    input_tokens: usage.input_tokens,
                    output_tokens: usage.output_tokens,
                    cache_read_input_tokens: usage.cache_read_input_tokens,
                    cache_creation_input_tokens: usage.cache_creation_input_tokens,
                },
            );
        }

        let text = result
            .content
            .into_iter()
            .filter_map(|block| {
                if let ClaudeContentBlock::Text { text } = block {
                    Some(text)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("");

        Ok(text)
    }

    /// Check if a memory is relevant to the current context
    /// Returns (is_relevant, explanation)
    pub async fn check_relevance(
        &self,
        memory_content: &str,
        current_context: &str,
    ) -> Result<(bool, String)> {
        let system = r#"You are a memory relevance checker. Your job is to determine if a stored memory is relevant to the current context.

Respond in this exact format:
RELEVANT: yes/no
REASON: <brief explanation>

Be conservative - only say "yes" if the memory would actually be useful for the current task."#;

        let prompt = format!(
            "## Stored Memory\n{}\n\n## Current Context\n{}\n\nIs this memory relevant to the current context?",
            memory_content, current_context
        );

        let response = self.complete(system, &prompt).await?;

        // Parse response
        let mut is_relevant = false;
        for line in response.lines() {
            let line = line.trim();
            if line.len() >= 9 && line[..9].eq_ignore_ascii_case("relevant:") {
                let value = line[9..].trim();
                is_relevant = value.eq_ignore_ascii_case("yes") || value.starts_with("yes");
                break;
            }
        }
        let reason = response
            .lines()
            .find(|line| line.to_lowercase().starts_with("reason:"))
            .map(|line| line.trim_start_matches(|c: char| !c.is_alphabetic()).trim())
            .unwrap_or(&response)
            .to_string();

        Ok((is_relevant, reason))
    }

    /// Check if new information contradicts existing information
    /// Returns true if the two statements are contradictory
    pub async fn check_contradiction(
        &self,
        new_content: &str,
        existing_content: &str,
    ) -> Result<bool> {
        let system = "You are a contradiction detector. Given two statements, determine if the new information directly contradicts the existing information. Reply with exactly YES or NO.";

        let prompt = format!(
            "## Existing Information\n{}\n\n## New Information\n{}\n\nDoes the new information contradict the existing information?",
            existing_content, new_content
        );

        let response = self.complete(system, &prompt).await?;
        let trimmed = response.trim().to_uppercase();
        Ok(trimmed.starts_with("YES"))
    }

    /// Extract memories from a session transcript
    pub async fn extract_memories(&self, transcript: &str) -> Result<Vec<ExtractedMemory>> {
        self.extract_memories_with_existing(transcript, &[]).await
    }

    /// Extract memories from a session transcript, aware of what's already stored.
    pub async fn extract_memories_with_existing(
        &self,
        transcript: &str,
        existing: &[String],
    ) -> Result<Vec<ExtractedMemory>> {
        let mut system = String::from(
            r#"You are a memory extraction assistant. Extract important NEW learnings from the conversation that should be remembered for future sessions.

Categories (use EXACTLY one of these):
- fact: Technical facts about the codebase, architecture, patterns, dependencies, tools, environment
- preference: User preferences, workflow habits, UX expectations, coding style, conventions, how they want the assistant to behave
- correction: Mistakes that were corrected, bugs found and fixed, wrong assumptions, things the user corrected
- entity: Named entities worth tracking - people, projects, services, repos, teams

Categorization rules:
- If it describes what the USER WANTS or HOW THEY LIKE THINGS, it is "preference", not "fact"
- If it describes a BUG FIX or MISTAKE, it is "correction", not "fact"
- "fact" is for objective technical information about code/systems, not user behavior

IMPORTANT - Do NOT extract:
- Transient debugging details, compile errors, or intermediate build steps
- Specific commit hashes, git operations, or "changes were committed/pushed" details
- Line-by-line code changes like "X was updated to Y in file Z" - these belong in git history, not memory
- Self-evident project context (e.g., the project name, repo URL, language) that is already in the system prompt
- Redundant variations of information already known (check the "Already known" list carefully)

Quality bar: Only extract information that would ACTUALLY BE USEFUL if recalled in a future session on a different topic. Ask: "Would a developer benefit from knowing this weeks from now?"

For each memory, output in this format (one per line):
CATEGORY|CONTENT|TRUST

Where:
- CATEGORY is one of: fact, preference, correction, entity
- CONTENT is a concise statement (1-2 sentences max, under 200 characters preferred)
- TRUST is one of: high (user stated), medium (observed), low (inferred)

Output ONLY the formatted lines, no other text. If no NEW memories worth extracting, output nothing."#,
        );

        if !existing.is_empty() {
            system.push_str("\n\nAlready known (do NOT re-extract these or close paraphrases):\n");
            for mem in existing.iter().take(80) {
                system.push_str("- ");
                system.push_str(crate::util::truncate_str(mem, 150));
                system.push('\n');
            }
        }

        let response = self.complete(&system, transcript).await?;

        let memories = response
            .lines()
            .filter(|line| line.contains('|'))
            .filter_map(|line| {
                let parts: Vec<&str> = line.split('|').collect();
                if parts.len() >= 3 {
                    Some(ExtractedMemory {
                        category: parts[0].trim().to_lowercase(),
                        content: parts[1].trim().to_string(),
                        trust: parts[2].trim().to_lowercase(),
                    })
                } else {
                    None
                }
            })
            .collect();

        Ok(memories)
    }
}

impl Default for Sidecar {
    fn default() -> Self {
        Self::new()
    }
}

/// The public model constant for backward compatibility in tests.
#[cfg(test)]
pub const SIDECAR_FAST_MODEL: &str = SIDECAR_OPENAI_MODEL;

#[path = "sidecar/response_helpers.rs"]
mod response_helpers;
use response_helpers::{
    anthropic_sidecar_prefers_api_key, build_claude_api_key_system_param,
    build_claude_system_param, build_openai_request, classify_openai_model_unavailable,
    collect_openai_sse_text, extract_openai_response_text, is_anthropic_oauth_forbidden,
    is_openai_model_unavailable, record_openai_sidecar_usage, resolve_openai_request_model,
};
#[cfg(test)]
use response_helpers::{openai_sidecar_response_model, parse_openai_usage};
enum OpenAiSidecarError {
    Api { status: StatusCode, body: String },
    Other(anyhow::Error),
}

impl OpenAiSidecarError {
    fn other(err: anyhow::Error) -> Self {
        Self::Other(err)
    }

    fn into_anyhow(self) -> anyhow::Error {
        match self {
            Self::Api { status, body } => SidecarHttpError {
                provider: "OpenAI",
                status,
                body,
            }
            .into(),
            Self::Other(err) => err,
        }
    }
}

/// A memory extracted by the sidecar
#[derive(Debug, Clone)]
pub struct ExtractedMemory {
    pub category: String,
    pub content: String,
    pub trust: String,
}

#[derive(Deserialize)]
struct SseEvent {
    #[serde(rename = "type")]
    kind: String,
    delta: Option<String>,
    error: Option<serde_json::Value>,
    #[serde(default)]
    response: Option<serde_json::Value>,
}

// Claude API types

#[derive(Serialize, Debug)]
#[serde(rename_all = "snake_case", tag = "type")]
enum ClaudeThinking {
    Enabled {
        budget_tokens: u32,
    },
    Adaptive {
        #[serde(skip_serializing_if = "Option::is_none")]
        display: Option<&'static str>,
    },
}

/// Effort control for models that accept `output_config: {effort}`.
#[derive(Serialize)]
struct ClaudeOutputConfig {
    effort: String,
}

/// Reasoning request parts for the Claude sidecar path, derived from
/// `agents.memory_effort` and the model's capability set (single source of
/// truth: `jcode_provider_core::anthropic_reasoning_caps`).
///
/// Mirrors the runtime's `build_reasoning_request_parts_with_effort`:
/// - `output_config` effort when the model supports it,
/// - a manual thinking budget otherwise,
/// - nothing when the model has no reasoning control or the effort is `none`.
///
/// Claude requires `thinking.budget_tokens` to be strictly smaller than
/// `max_tokens`. When a small configured response limit would leave no answer
/// room above the minimum thinking budget, the request limit is raised so memory
/// extraction can still use manual thinking and return text.
fn claude_reasoning_parts(
    model: &str,
    effort: Option<&str>,
    max_tokens: u32,
) -> (Option<ClaudeThinking>, Option<ClaudeOutputConfig>, u32) {
    let effort = effort::normalized_claude_effort(effort);
    let Some(effort) = effort.as_deref() else {
        return (None, None, max_tokens);
    };
    let caps = jcode_provider_core::anthropic::anthropic_reasoning_caps(model);
    // Always-on thinking models (Opus 5.5, Fable 5.1) cannot disable thinking,
    // so `none` means the lowest supported effort, same mapping as the main
    // Claude runtime (`build_reasoning_request_parts_for_budget`). Without
    // this the early return below would drop the effort control entirely and
    // leave the model at its default (higher) effort.
    let effort = if effort == "none"
        && jcode_provider_core::anthropic::anthropic_thinking_always_on(model)
    {
        "low"
    } else {
        effort
    };
    if !caps.supports_reasoning_effort() || effort == "none" {
        return (None, None, max_tokens);
    }
    // Both controls are independent, like the runtime: models with both
    // (Opus 4.5) send output_config effort AND a manual budget.
    let output_config = caps.output_effort.then(|| {
        // Clamp levels the model doesn't accept, same ladder as the runtime.
        let resolved = if effort == "minimal" {
            "low"
        } else if matches!(effort, "max" | "xhigh") && !caps.xhigh_effort && !caps.max_effort {
            "high"
        } else if effort == "max" && !caps.max_effort {
            "xhigh"
        } else if effort == "xhigh" && !caps.xhigh_effort {
            "high"
        } else {
            effort
        };
        ClaudeOutputConfig {
            effort: resolved.to_string(),
        }
    });
    // Manual-thinking models need a concrete budget; adaptive-capable models
    // need the `thinking` field present (without it the request runs without
    // thinking and `output_config.effort` alone does nothing); others rely on
    // output_config above.
    let thinking = if caps.manual_thinking {
        let budget = match effort {
            "minimal" | "low" => CLAUDE_MIN_THINKING_BUDGET,
            "medium" => 4_096,
            "high" => 8_192,
            "xhigh" | "max" => 16_384,
            _ => return (None, output_config, max_tokens),
        };
        // The effort-selected budget wins over the configured response limit:
        // clamping it down to `max_tokens - 1` collapses every effort above
        // `low` into the 1,024 minimum (greptile). Keep the requested budget
        // and raise the request limit instead so the answer keeps room.
        Some(ClaudeThinking::Enabled {
            budget_tokens: budget,
        })
    } else if caps.adaptive_thinking {
        // Mirrors the runtime's `reasoning_request::adaptive_thinking`: the
        // request carries `thinking` so the configured effort actually
        // enables adaptive thinking (greptile: without this branch Sonnet 4.6
        // ran memory extraction with no thinking at all).
        Some(ClaudeThinking::Adaptive {
            display: Some("summarized"),
        })
    } else {
        None
    };
    let request_max_tokens = match &thinking {
        Some(ClaudeThinking::Enabled { budget_tokens }) => {
            max_tokens.max(budget_tokens + CLAUDE_THINKING_ANSWER_HEADROOM)
        }
        // Adaptive thinking has no budget: the request limit is unchanged.
        _ => max_tokens,
    };
    (thinking, output_config, request_max_tokens)
}

#[derive(Serialize)]
struct ClaudeMessagesRequest<'a> {
    model: &'a str,
    max_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    system: Option<ClaudeApiSystem<'a>>,
    messages: Vec<ClaudeMessage<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<ClaudeThinking>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_config: Option<ClaudeOutputConfig>,
}

#[derive(Serialize)]
struct ClaudeMessage<'a> {
    role: &'a str,
    content: &'a str,
}

#[derive(Serialize)]
#[serde(untagged)]
enum ClaudeApiSystem<'a> {
    Blocks(Vec<ClaudeApiSystemBlock<'a>>),
}

#[derive(Serialize)]
struct ClaudeApiSystemBlock<'a> {
    #[serde(rename = "type")]
    block_type: &'static str,
    text: &'a str,
}

#[derive(Deserialize)]
struct ClaudeMessagesResponse {
    model: Option<String>,
    content: Vec<ClaudeContentBlock>,
    usage: Option<ClaudeUsage>,
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum ClaudeContentBlock {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct ClaudeUsage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    cache_read_input_tokens: Option<u64>,
    #[serde(default)]
    cache_creation_input_tokens: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::codex;
    use std::ffi::OsString;
    #[test]
    fn sidecar_model_metadata_never_infers_configured_identity() {
        assert_eq!(
            jcode_provider_core::nonempty_response_model(Some("served-snapshot")),
            Some("served-snapshot")
        );
        assert_eq!(
            jcode_provider_core::nonempty_response_model(Some(" served-snapshot ")),
            Some("served-snapshot")
        );
        for reported in [None, Some(""), Some("  ")] {
            assert_eq!(jcode_provider_core::nonempty_response_model(reported), None);
        }
        for (body, expected) in [
            (
                serde_json::json!({"model": " served-snapshot "}),
                Some("served-snapshot"),
            ),
            (serde_json::json!({"model": " "}), None),
            (serde_json::json!({"model": 42}), None),
            (serde_json::json!({}), None),
        ] {
            assert_eq!(openai_sidecar_response_model(Some(&body)), expected);
        }
        assert_eq!(openai_sidecar_response_model(None), None);
        let parsed: ClaudeMessagesResponse = serde_json::from_value(serde_json::json!({
            "model": "claude-served-snapshot", "content": []
        }))
        .unwrap();
        assert_eq!(parsed.model.as_deref(), Some("claude-served-snapshot"));
    }

    #[test]
    fn parses_openai_responses_usage_with_cached_subset() {
        let usage = serde_json::json!({
            "input_tokens": 1200,
            "input_tokens_details": {"cached_tokens": 900},
            "output_tokens": 80,
            "total_tokens": 1280
        });
        let parsed = parse_openai_usage(&usage).expect("usage parsed");
        assert_eq!(parsed.input_tokens, 1200);
        assert_eq!(parsed.output_tokens, 80);
        assert_eq!(parsed.cache_read_input_tokens, Some(900));
        assert_eq!(parsed.cache_creation_input_tokens, None);
        assert!(parse_openai_usage(&serde_json::json!({})).is_none());
    }
    #[test]
    fn sse_completed_event_exposes_response_usage() {
        let data = r#"{"type":"response.completed","response":{"model":"served-snapshot","usage":{"input_tokens":10,"output_tokens":3}}}"#;
        let event: SseEvent = serde_json::from_str(data).expect("sse event");
        assert_eq!(
            openai_sidecar_response_model(event.response.as_ref()),
            Some("served-snapshot")
        );
        let usage = event
            .response
            .as_ref()
            .and_then(|r| r.get("usage"))
            .and_then(parse_openai_usage)
            .expect("usage");
        assert_eq!(usage.input_tokens, 10);
        assert_eq!(usage.output_tokens, 3);
    }
    #[test]
    fn claude_response_usage_includes_cache_buckets() {
        let body = r#"{"content":[{"type":"text","text":"ok"}],"usage":{"input_tokens":5,"output_tokens":2,"cache_read_input_tokens":400,"cache_creation_input_tokens":30}}"#;
        let parsed: ClaudeMessagesResponse = serde_json::from_str(body).expect("claude response");
        let usage = parsed.usage.expect("usage");
        assert_eq!(usage.input_tokens, 5);
        assert_eq!(usage.output_tokens, 2);
        assert_eq!(usage.cache_read_input_tokens, Some(400));
        assert_eq!(usage.cache_creation_input_tokens, Some(30));
    }
    struct EnvVarGuard {
        key: &'static str,
        previous: Option<OsString>,
    }
    impl EnvVarGuard {
        fn set_path(key: &'static str, value: &std::path::Path) -> Self {
            let previous = jcode_env::var_os(key);
            crate::env::set_var(key, value);
            Self { key, previous }
        }

        fn set(key: &'static str, value: &str) -> Self {
            let previous = jcode_env::var_os(key);
            crate::env::set_var(key, value);
            Self { key, previous }
        }

        fn unset(key: &'static str) -> Self {
            let previous = jcode_env::var_os(key);
            crate::env::remove_var(key);
            Self { key, previous }
        }
    }
    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            if let Some(previous) = &self.previous {
                crate::env::set_var(self.key, previous);
            } else {
                crate::env::remove_var(self.key);
            }
        }
    }
    #[test]
    fn test_sidecar_fast_model() {
        assert_eq!(SIDECAR_FAST_MODEL, "gpt-5.6-luna");
        assert_eq!(SIDECAR_CLAUDE_MODEL, "claude-haiku-4-5-20251001");
    }
    #[test]
    fn sidecar_http_error_classifies_permanent_client_failures() {
        for status in [
            StatusCode::BAD_REQUEST,
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
        ] {
            let error: anyhow::Error = SidecarHttpError {
                provider: "test",
                status,
                body: "failure".to_string(),
            }
            .into();
            assert_eq!(classify_error(&error), SidecarErrorKind::Permanent);
        }
    }
    #[test]
    fn sidecar_http_error_classifies_retryable_failures() {
        for status in [StatusCode::TOO_MANY_REQUESTS, StatusCode::BAD_GATEWAY] {
            let error: anyhow::Error = SidecarHttpError {
                provider: "test",
                status,
                body: "failure".to_string(),
            }
            .into();
            assert_eq!(classify_error(&error), SidecarErrorKind::Transient);
        }
        assert_eq!(
            classify_error(&anyhow::anyhow!("connection reset")),
            SidecarErrorKind::Transient
        );
    }
    #[test]
    fn test_backend_selection_prefers_openai() {
        // Make backend selection deterministic by isolating credentials.
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
        let _openai = EnvVarGuard::unset("OPENAI_API_KEY");

        codex::upsert_account_from_tokens("openai-1", "sk-test-key-123", "", None, None)
            .expect("write OpenAI test auth");
        crate::auth::claude::upsert_account(crate::auth::claude::AnthropicAccount {
            label: "claude-1".to_string(),
            access: "claude-access".to_string(),
            refresh: "claude-refresh".to_string(),
            expires: 4_102_444_800_000,
            email: None,
            scopes: Vec::new(),
            subscription_type: None,
        })
        .expect("write Claude test auth");

        let sidecar = Sidecar::with_configured_model(None, None);
        assert_eq!(sidecar.backend, SidecarBackend::OpenAI);
        assert_eq!(sidecar.model, SIDECAR_OPENAI_MODEL);
        codex::set_active_account_override(None);
        crate::auth::claude::set_active_account_override(None);
    }
    #[test]
    fn test_chatgpt_oauth_uses_luna_with_no_reasoning_when_available() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
        codex::set_active_account_override(Some("openai-1".to_string()));
        crate::provider::clear_all_model_unavailability_for_account();
        crate::provider::populate_account_models(vec![
            SIDECAR_OPENAI_MODEL.to_string(),
            SIDECAR_OPENAI_OAUTH_FALLBACK_MODEL.to_string(),
        ]);

        let (model, reasoning) = resolve_openai_request_model(SIDECAR_OPENAI_MODEL, true);
        assert_eq!(model, SIDECAR_OPENAI_MODEL);
        assert_eq!(reasoning, Some(SIDECAR_OPENAI_REASONING));

        codex::set_active_account_override(None);
    }
    #[test]
    fn test_chatgpt_oauth_falls_back_to_gpt_5_4_low_when_luna_unavailable() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
        codex::set_active_account_override(Some("openai-1".to_string()));
        crate::provider::clear_all_model_unavailability_for_account();
        crate::provider::populate_account_models(vec![
            SIDECAR_OPENAI_OAUTH_FALLBACK_MODEL.to_string(),
        ]);

        let (model, reasoning) = resolve_openai_request_model(SIDECAR_OPENAI_MODEL, true);
        assert_eq!(model, SIDECAR_OPENAI_OAUTH_FALLBACK_MODEL);
        assert_eq!(reasoning, Some(SIDECAR_OPENAI_OAUTH_FALLBACK_REASONING));

        codex::set_active_account_override(None);
    }
    #[test]
    fn test_build_openai_request_uses_configured_default_and_fallback_reasoning() {
        let request = build_openai_request(
            SIDECAR_OPENAI_OAUTH_FALLBACK_MODEL,
            "system",
            "hello",
            true,
            Some(SIDECAR_OPENAI_OAUTH_FALLBACK_REASONING),
        );
        assert_eq!(request["model"], SIDECAR_OPENAI_OAUTH_FALLBACK_MODEL);
        assert_eq!(
            request["reasoning"],
            serde_json::json!({"effort": SIDECAR_OPENAI_OAUTH_FALLBACK_REASONING})
        );

        let luna_request = build_openai_request(
            SIDECAR_OPENAI_MODEL,
            "system",
            "hello",
            true,
            Some(SIDECAR_OPENAI_REASONING),
        );
        assert_eq!(luna_request["model"], SIDECAR_OPENAI_MODEL);
        assert_eq!(
            luna_request["reasoning"],
            serde_json::json!({"effort": SIDECAR_OPENAI_REASONING})
        );
    }
    #[test]
    fn test_openai_api_key_mode_uses_luna_with_no_reasoning() {
        let (model, reasoning) = resolve_openai_request_model(SIDECAR_OPENAI_MODEL, false);
        assert_eq!(model, SIDECAR_OPENAI_MODEL);
        assert_eq!(reasoning, Some(SIDECAR_OPENAI_REASONING));
    }
    // ---- Provider-backed sidecar (works on ALL providers) -------------------
    /// Minimal provider stub that echoes a fixed reply for `complete`, so the
    /// default `complete_simple` path the sidecar uses can be exercised without
    /// network access. Stands in for any of the 8 real providers.
    struct StubProvider {
        name: &'static str,
        reply: String,
    }
    #[async_trait::async_trait]
    impl crate::provider::Provider for StubProvider {
        async fn complete(
            &self,
            _messages: &[crate::message::Message],
            _tools: &[crate::message::ToolDefinition],
            _system: &str,
            _resume_session_id: Option<&str>,
        ) -> Result<crate::provider::EventStream> {
            let reply = self.reply.clone();
            let stream = futures::stream::once(async move {
                Ok(jcode_message_types::StreamEvent::TextDelta(reply))
            });
            Ok(Box::pin(stream))
        }

        fn name(&self) -> &str {
            self.name
        }

        fn model(&self) -> String {
            format!("{}-model", self.name)
        }

        fn fork(&self) -> std::sync::Arc<dyn crate::provider::Provider> {
            std::sync::Arc::new(StubProvider {
                name: self.name,
                reply: self.reply.clone(),
            })
        }
    }
    /// Stub that records the model it was switched to.
    struct SwitchableProvider(std::sync::Mutex<String>);
    #[async_trait::async_trait]
    impl crate::provider::Provider for SwitchableProvider {
        async fn complete(
            &self,
            _messages: &[crate::message::Message],
            _tools: &[crate::message::ToolDefinition],
            _system: &str,
            _resume_session_id: Option<&str>,
        ) -> Result<crate::provider::EventStream> {
            anyhow::bail!("no network in tests")
        }

        fn name(&self) -> &str {
            "switchable"
        }

        fn model(&self) -> String {
            self.0.lock().unwrap().clone()
        }

        fn set_model(&self, model: &str) -> Result<()> {
            *self.0.lock().unwrap() = model.to_string();
            Ok(())
        }

        fn fork(&self) -> std::sync::Arc<dyn crate::provider::Provider> {
            std::sync::Arc::new(SwitchableProvider(std::sync::Mutex::new(self.model())))
        }
    }
    /// The local TUI end-of-session path builds its sidecar with
    /// `for_session`, so a session's `/agents memory` choice must win over the
    /// global default there too.
    #[test]
    fn session_sidecar_uses_session_memory_model_override() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
        std::fs::write(
            temp.path().join("config.toml"),
            "[agents]\nmemory_model = \"global-memory-model\"\n",
        )
        .unwrap();
        crate::provider::set_active_provider(std::sync::Arc::new(SwitchableProvider(
            std::sync::Mutex::new("coordinator-model".into()),
        )));
        let mut session =
            crate::session::Session::create_with_id("sidecar_memory".into(), None, None);
        session.save_prepared().unwrap();
        session
            .set_agent_model_override("memory", Some("session-memory-model".into()))
            .unwrap();
        assert_eq!(
            Sidecar::for_session(&session).model_name(),
            "session-memory-model"
        );
        session.set_agent_model_override("memory", None).unwrap();
        assert_eq!(
            Sidecar::for_session(&session).model_name(),
            "global-memory-model"
        );
    }
    /// Alt+M writes `session.memory_model`; on the extraction path it must
    /// outrank both the `/agents memory` override and the config default.
    /// A missing or empty marker keeps the override chain unchanged.
    #[test]
    fn session_sidecar_memory_marker_beats_override_and_config() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
        std::fs::write(
            temp.path().join("config.toml"),
            "[agents]\nmemory_model = \"global-memory-model\"\n",
        )
        .unwrap();
        crate::config::invalidate_config_cache();
        crate::provider::set_active_provider(std::sync::Arc::new(SwitchableProvider(
            std::sync::Mutex::new("coordinator-model".into()),
        )));
        let mut session =
            crate::session::Session::create_with_id("sidecar_memory_marker".into(), None, None);
        session.save_prepared().unwrap();
        session
            .set_agent_model_override("memory", Some("override-memory-model".into()))
            .unwrap();

        session.memory_model = Some("marker-memory-model".into());
        assert_eq!(
            Sidecar::for_session(&session).model_name(),
            "marker-memory-model"
        );

        session.memory_model = Some(String::new());
        assert_eq!(
            Sidecar::for_session(&session).model_name(),
            "override-memory-model"
        );

        session.memory_model = None;
        assert_eq!(
            Sidecar::for_session(&session).model_name(),
            "override-memory-model"
        );
    }
    /// A routed Alt+M memory model (`openai-api:gpt-5.5`) must reach a forced
    /// dedicated backend as a bare API model, not as a transport route name.
    /// The provider backend keeps the routed name for set_model dispatch.
    #[test]
    fn session_sidecar_strips_route_prefix_for_forced_dedicated_backend() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
        let _openai = EnvVarGuard::unset("OPENAI_API_KEY");
        std::fs::write(
            temp.path().join("config.toml"),
            "[agents]\nmemory_sidecar_backend = \"openai\"\n",
        )
        .unwrap();
        crate::config::invalidate_config_cache();

        let mut session =
            crate::session::Session::create_with_id("sidecar_routed_dedicated".into(), None, None);
        session.save_prepared().unwrap();
        session.memory_model = Some("openai-api:gpt-5.5".into());
        let sidecar = Sidecar::for_session(&session);
        assert_eq!(sidecar.backend, SidecarBackend::OpenAI);
        assert_eq!(sidecar.model, "gpt-5.5");

        std::fs::write(
            temp.path().join("config.toml"),
            "[agents]\nmemory_sidecar_backend = \"provider\"\n",
        )
        .unwrap();
        crate::config::invalidate_config_cache();
        crate::provider::set_active_provider(std::sync::Arc::new(SwitchableProvider(
            std::sync::Mutex::new("coordinator-model".into()),
        )));
        let sidecar = Sidecar::for_session(&session);
        assert_eq!(sidecar.backend, SidecarBackend::Provider);
        assert_eq!(
            sidecar.provider_model_override.as_deref(),
            Some("openai-api:gpt-5.5")
        );
    }
    /// With NO OpenAI/Claude credentials, the sidecar must select the live
    /// agent provider (the universal path) instead of failing. This is the core
    /// guarantee that memory features work on every provider, not just two.
    #[test]
    fn sidecar_uses_active_provider_when_no_oauth_creds() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
        let _openai = EnvVarGuard::unset("OPENAI_API_KEY");

        // Simulate running on a non-OpenAI/Claude provider (e.g. Gemini).
        crate::provider::set_active_provider(std::sync::Arc::new(StubProvider {
            name: "gemini",
            reply: "[2,1]".to_string(),
        }));

        let sidecar = Sidecar::with_configured_model(None, None);
        assert_eq!(
            sidecar.backend_name(),
            "provider",
            "with no OAuth creds, the sidecar must route through the active provider"
        );

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let out = rt
            .block_on(sidecar.complete("rank these", "1. a\n2. b"))
            .expect("provider-backed completion should succeed");
        assert_eq!(out, "[2,1]", "sidecar must return the provider's text");
    }
    #[test]
    fn provider_sidecar_keeps_the_route_selected_at_construction() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
        let _openai = EnvVarGuard::unset("OPENAI_API_KEY");

        crate::provider::set_active_provider(std::sync::Arc::new(StubProvider {
            name: "configured-profile",
            reply: "configured-profile-response".to_string(),
        }));
        let sidecar = Sidecar::with_configured_model(None, None);

        // Model switches and catalog refreshes can replace the process-global
        // provider while a background memory request is queued. Dispatch must
        // still use the exact profile fork selected above.
        crate::provider::set_active_provider(std::sync::Arc::new(StubProvider {
            name: "fallback-route",
            reply: "wrong-fallback-response".to_string(),
        }));

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let out = rt
            .block_on(sidecar.complete("extract memories", "conversation"))
            .expect("provider-backed completion should retain its route");

        assert_eq!(sidecar.model_name(), "configured-profile-model");
        assert_eq!(out, "configured-profile-response");
    }
    /// Every provider jcode supports should drive the sidecar end-to-end via the
    /// universal `complete_simple` path. We iterate over each provider label to
    /// make the "works for ALL providers" guarantee explicit and regression-proof.
    #[test]
    fn sidecar_provider_path_works_for_all_providers() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
        let _openai = EnvVarGuard::unset("OPENAI_API_KEY");

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        for provider in [
            "claude",
            "openai",
            "copilot",
            "antigravity",
            "gemini",
            "cursor",
            "bedrock",
            "openrouter",
        ] {
            crate::provider::set_active_provider(std::sync::Arc::new(StubProvider {
                name: provider,
                reply: "[1]".to_string(),
            }));
            let sidecar = Sidecar::with_configured_model(None, None);
            assert_eq!(
                sidecar.backend_name(),
                "provider",
                "{provider}: sidecar should use the provider path with no OAuth creds"
            );
            let out = rt
                .block_on(sidecar.complete("sys", "user"))
                .unwrap_or_else(|e| panic!("{provider}: provider-backed completion failed: {e}"));
            assert_eq!(out, "[1]", "{provider}: sidecar must echo provider output");
        }
    }
    #[test]
    fn llm_backend_available_fallback_none_with_nothing_marked_is_false() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
        let _openai = EnvVarGuard::unset("OPENAI_API_KEY");
        let _model = EnvVarGuard::unset("JCODE_MEMORY_MODEL");
        let _backend = EnvVarGuard::unset("JCODE_MEMORY_SIDECAR_BACKEND");
        let _fallback = EnvVarGuard::set("JCODE_MEMORY_SIDECAR_FALLBACK", "none");

        crate::provider::set_active_provider(std::sync::Arc::new(StubProvider {
            name: "configured-profile",
            reply: "reply".to_string(),
        }));
        crate::config::invalidate_config_cache();
        clear_llm_backend_available_cache_for_tests();

        assert!(
            !Sidecar::llm_backend_available(),
            "fallback=none with no model/backend/marker marked must report unavailable"
        );
    }

    #[test]
    fn llm_backend_available_fallback_none_with_explicit_backend_is_true() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
        let _openai = EnvVarGuard::unset("OPENAI_API_KEY");
        let _model = EnvVarGuard::unset("JCODE_MEMORY_MODEL");
        let _backend = EnvVarGuard::set("JCODE_MEMORY_SIDECAR_BACKEND", "provider");
        let _fallback = EnvVarGuard::set("JCODE_MEMORY_SIDECAR_FALLBACK", "none");

        crate::provider::set_active_provider(std::sync::Arc::new(StubProvider {
            name: "configured-profile",
            reply: "reply".to_string(),
        }));
        crate::config::invalidate_config_cache();
        clear_llm_backend_available_cache_for_tests();

        assert!(
            Sidecar::llm_backend_available(),
            "explicit memory_sidecar_backend=provider must win over fallback=none"
        );
    }

    #[test]
    fn llm_backend_available_fallback_none_with_configured_model_is_true() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
        let _openai = EnvVarGuard::unset("OPENAI_API_KEY");
        let _model = EnvVarGuard::set("JCODE_MEMORY_MODEL", "claude-sonnet-4-5");
        let _backend = EnvVarGuard::unset("JCODE_MEMORY_SIDECAR_BACKEND");
        let _fallback = EnvVarGuard::set("JCODE_MEMORY_SIDECAR_FALLBACK", "none");

        crate::provider::set_active_provider(std::sync::Arc::new(StubProvider {
            name: "configured-profile",
            reply: "reply".to_string(),
        }));
        crate::config::invalidate_config_cache();
        clear_llm_backend_available_cache_for_tests();

        assert!(
            Sidecar::llm_backend_available(),
            "a marked memory_model must keep the sidecar available even with fallback=none"
        );
    }

    #[test]
    fn llm_backend_available_fallback_none_with_session_choice_is_true() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
        let _openai = EnvVarGuard::unset("OPENAI_API_KEY");
        let _model = EnvVarGuard::unset("JCODE_MEMORY_MODEL");
        let _backend = EnvVarGuard::unset("JCODE_MEMORY_SIDECAR_BACKEND");
        let _fallback = EnvVarGuard::set("JCODE_MEMORY_SIDECAR_FALLBACK", "none");

        crate::provider::set_active_provider(std::sync::Arc::new(StubProvider {
            name: "configured-profile",
            reply: "reply".to_string(),
        }));
        crate::config::invalidate_config_cache();
        clear_llm_backend_available_cache_for_tests();

        let mut session =
            crate::session::Session::create_with_id("sidecar_gate_session".into(), None, None);
        session.save_prepared().unwrap();

        assert!(
            !Sidecar::llm_backend_available_for_session(Some(&session)),
            "no session choice and fallback=none must still report unavailable"
        );

        session.memory_model = Some("copilot:gpt-5.6-luna".into());
        assert!(
            Sidecar::llm_backend_available_for_session(Some(&session)),
            "a session-level Alt+M marker must lift the fallback=none gate"
        );
    }

    /// The forced OpenAI backend must never cross to Claude on retry: when
    /// `memory_sidecar_backend = "openai"` is set, the OpenAI-side Claude
    /// fallback branch stays in-band and the error propagates instead.
    #[test]
    fn forced_openai_backend_stays_in_band() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
        std::fs::write(
            temp.path().join("config.toml"),
            "[agents]\nmemory_sidecar_backend = \"openai\"\n",
        )
        .unwrap();
        crate::config::invalidate_config_cache();
        crate::provider::set_active_provider(std::sync::Arc::new(StubProvider {
            name: "configured-profile",
            reply: "reply".to_string(),
        }));
        let sidecar = Sidecar::with_session_memory_model(None, Some("openai".into()), None);
        assert_eq!(sidecar.backend_name(), "openai");
    }

    #[test]
    fn llm_backend_available_fallback_none_with_persisted_marker_is_true() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
        let _openai = EnvVarGuard::unset("OPENAI_API_KEY");
        let _model = EnvVarGuard::unset("JCODE_MEMORY_MODEL");
        let _backend = EnvVarGuard::unset("JCODE_MEMORY_SIDECAR_BACKEND");
        let _fallback = EnvVarGuard::set("JCODE_MEMORY_SIDECAR_FALLBACK", "none");

        // Persist the TUI Alt+M marker in the temp JCODE_HOME.
        let mut store = crate::memory::MemoryModelStore::default();
        store.set_model(Some("gpt-5.5".to_string()));
        crate::memory::save_memory_model_store(&store).unwrap();

        crate::provider::set_active_provider(std::sync::Arc::new(StubProvider {
            name: "configured-profile",
            reply: "reply".to_string(),
        }));
        crate::config::invalidate_config_cache();
        clear_llm_backend_available_cache_for_tests();

        assert!(
            Sidecar::llm_backend_available(),
            "the persisted TUI memory-model marker must keep the sidecar available even with fallback=none"
        );
    }

    #[test]
    fn dormant_sidecar_is_explicit_not_model_string_sentinel() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
        let _openai = EnvVarGuard::unset("OPENAI_API_KEY");
        let _model = EnvVarGuard::unset("JCODE_MEMORY_MODEL");
        let _backend = EnvVarGuard::unset("JCODE_MEMORY_SIDECAR_BACKEND");
        let _fallback = EnvVarGuard::set("JCODE_MEMORY_SIDECAR_FALLBACK", "none");
        crate::config::invalidate_config_cache();

        let sidecar = Sidecar::with_session_memory_model(None, None, None);
        assert!(sidecar.is_dormant());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let out = rt.block_on(sidecar.complete("sys", "user"));
        assert!(out.is_err(), "dormant sidecar must refuse completion");

        // An empty session model string is NOT dormancy: it must fall through
        // to config/persisted resolution, never encode a sentinel state.
        let selection = Sidecar::resolve_memory_sidecar_selection(None, None, Some(String::new()));
        assert!(matches!(selection, MemorySidecarSelection::Dormant));
    }

    #[test]
    fn test_is_anthropic_oauth_forbidden() {
        // The exact error string the sidecar surfaces from a forbidden OAuth org.
        let forbidden = anyhow::anyhow!(
            "Claude API error (403 Forbidden): {{\"type\":\"error\",\"error\":{{\"type\":\"permission_error\",\"message\":\"OAuth authentication is currently not allowed for this organization.\"}}}}"
        );
        assert!(is_anthropic_oauth_forbidden(&forbidden));

        // Unrelated failures must NOT trigger the API-key fallback.
        assert!(!is_anthropic_oauth_forbidden(&anyhow::anyhow!(
            "Claude API error (401 Unauthorized): bad token"
        )));
        assert!(!is_anthropic_oauth_forbidden(&anyhow::anyhow!(
            "Failed to send request to Claude API"
        )));
        // A 403 from a permission_error (the organization gate) still counts even
        // if the human-readable message phrasing changes slightly.
        assert!(is_anthropic_oauth_forbidden(&anyhow::anyhow!(
            "Claude API error (403 Forbidden): {{\"error\":{{\"type\":\"permission_error\"}}}}"
        )));
    }
    #[test]
    fn claude_serialized_builder_body_survives_request_drop() {
        for oauth in [false, true] {
            for system in ["", "be terse λ"] {
                let request = ClaudeMessagesRequest {
                    model: "test-claude",
                    max_tokens: 42,
                    system: if oauth {
                        build_claude_system_param(system)
                    } else {
                        build_claude_api_key_system_param(system)
                    },
                    messages: vec![ClaudeMessage {
                        role: "user",
                        content: "hello\n\"world\"",
                    }],
                    thinking: None,
                    output_config: None,
                };
                let builder = reqwest::Client::new()
                    .post("http://127.0.0.1/unused")
                    .json(&request);
                drop(request);
                let built = builder.build().unwrap();
                let actual: serde_json::Value =
                    serde_json::from_slice(built.body().unwrap().as_bytes().unwrap()).unwrap();
                let mut expected = serde_json::json!({
                    "model": "test-claude", "max_tokens": 42,
                    "messages": [{"role": "user", "content": "hello\n\"world\""}]
                });
                let mut blocks = Vec::new();
                if oauth {
                    blocks.push(
                        serde_json::json!({"type": "text", "text": CLAUDE_OAUTH_BILLING_BLOCK}),
                    );
                }
                if !system.is_empty() {
                    blocks.push(serde_json::json!({"type": "text", "text": system}));
                }
                if !blocks.is_empty() {
                    expected["system"] = serde_json::json!(blocks);
                }
                assert_eq!(actual, expected);
            }
        }
    }

    #[test]
    fn test_build_claude_api_key_system_param_omits_identity_spoof() {
        // API-key path carries no OAuth billing block.
        let none = build_claude_api_key_system_param("");
        assert!(none.is_none(), "empty system => no system param");

        let ClaudeApiSystem::Blocks(blocks) =
            build_claude_api_key_system_param("be terse").expect("system present");
        assert_eq!(blocks.len(), 1, "only the caller's system prompt is sent");
        assert_eq!(blocks[0].text, "be terse");

        // The OAuth builder adds only the billing block, no identity sentence.
        let ClaudeApiSystem::Blocks(oauth_blocks) =
            build_claude_system_param("be terse").expect("oauth system present");
        assert_eq!(oauth_blocks.len(), 2);
        assert_eq!(oauth_blocks[0].text, CLAUDE_OAUTH_BILLING_BLOCK);
        assert_eq!(oauth_blocks[1].text, "be terse");
        assert!(
            !oauth_blocks
                .iter()
                .any(|b| b.text.contains("You are Claude Code") || b.text.contains("Agent SDK")),
            "oauth path must not inject a Claude identity sentence"
        );
    }
    #[test]
    fn test_anthropic_sidecar_prefers_api_key_respects_pinned_mode() {
        // Pinning the runtime to API-key mode must make the sidecar prefer the key.
        let _g =
            EnvVarGuard::set_path("JCODE_RUNTIME_PROVIDER", std::path::Path::new("claude-api"));
        assert!(
            anthropic_sidecar_prefers_api_key(),
            "claude-api runtime => prefer API key"
        );

        // Pinning to OAuth mode must NOT prefer the key.
        let _g2 = EnvVarGuard::set_path("JCODE_RUNTIME_PROVIDER", std::path::Path::new("claude"));
        assert!(
            !anthropic_sidecar_prefers_api_key(),
            "claude (oauth) runtime => do not force API key"
        );
    }
    /// Explicit `openai` backend must select OpenAI even when no Codex
    /// credentials exist (the backend is forced, not auto-selected).
    #[test]
    fn test_explicit_openai_backend_selects_openai() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
        let _openai = EnvVarGuard::unset("OPENAI_API_KEY");

        // No credentials at all, but "openai" is forced.
        let sidecar = Sidecar::with_configured_model(None, Some("openai".to_string()));
        assert_eq!(sidecar.backend, SidecarBackend::OpenAI);
        assert_eq!(sidecar.model, SIDECAR_OPENAI_MODEL);
    }
    /// Explicit `openai` backend with a custom `memory_model` uses that model.
    #[test]
    fn test_explicit_openai_backend_uses_configured_model() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
        let _openai = EnvVarGuard::unset("OPENAI_API_KEY");

        let sidecar =
            Sidecar::with_configured_model(Some("gpt-4o".to_string()), Some("openai".to_string()));
        assert_eq!(sidecar.backend, SidecarBackend::OpenAI);
        assert_eq!(sidecar.model, "gpt-4o");
    }
    /// Explicit `claude` backend must select Claude.
    #[test]
    fn test_explicit_claude_backend_selects_claude() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
        let _openai = EnvVarGuard::unset("OPENAI_API_KEY");

        let sidecar = Sidecar::with_configured_model(None, Some("claude".to_string()));
        assert_eq!(sidecar.backend, SidecarBackend::Claude);
        assert_eq!(sidecar.model, SIDECAR_CLAUDE_MODEL);
    }
    /// Explicit `claude` backend with a custom `memory_model` uses that model.
    #[test]
    fn test_explicit_claude_backend_uses_configured_model() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
        let _openai = EnvVarGuard::unset("OPENAI_API_KEY");

        let sidecar = Sidecar::with_configured_model(
            Some("claude-sonnet-4-5".to_string()),
            Some("claude".to_string()),
        );
        assert_eq!(sidecar.backend, SidecarBackend::Claude);
        assert_eq!(sidecar.model, "claude-sonnet-4-5");
    }
    /// Explicit `provider` backend selects the active provider and stores the
    /// `memory_model` override so it is actually passed via `set_model`.
    #[test]
    fn test_explicit_provider_backend_selects_provider() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
        let _openai = EnvVarGuard::unset("OPENAI_API_KEY");

        crate::provider::set_active_provider(std::sync::Arc::new(StubProvider {
            name: "gemini",
            reply: "ok".to_string(),
        }));

        let sidecar = Sidecar::with_configured_model(None, Some("provider".to_string()));
        assert_eq!(sidecar.backend, SidecarBackend::Provider);
        assert_eq!(sidecar.provider_model_override, None);
        assert_eq!(sidecar.model, "gemini-model");
    }
    /// `provider` backend with an explicit `memory_model` stores it as the
    /// override so `complete_via_provider` applies it via `set_model`.
    #[test]
    fn test_provider_backend_stores_memory_model_override() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
        let _openai = EnvVarGuard::unset("OPENAI_API_KEY");

        crate::provider::set_active_provider(std::sync::Arc::new(StubProvider {
            name: "openrouter",
            reply: "ok".to_string(),
        }));

        let sidecar = Sidecar::with_configured_model(
            Some("my-custom-model".to_string()),
            Some("provider".to_string()),
        );
        assert_eq!(sidecar.backend, SidecarBackend::Provider);
        assert_eq!(
            sidecar.provider_model_override.as_deref(),
            Some("my-custom-model"),
            "memory_model must be stored as override for the provider backend"
        );
        assert_eq!(sidecar.model, "my-custom-model");
    }
    /// `auto` with no credentials and no provider falls back to Claude
    /// placeholder (which gives an actionable error on use).
    #[test]
    fn test_auto_backend_falls_back_to_claude_placeholder() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
        let _openai = EnvVarGuard::unset("OPENAI_API_KEY");

        // Tests share a global active provider, so we cannot guarantee "no provider"
        // is set here. With no OAuth credentials, auto-select picks the active
        // provider if one is registered, or falls back to Claude as placeholder.
        // Both are valid outcomes for this isolated test environment.
        let sidecar = Sidecar::with_configured_model(None, None);
        assert!(
            matches!(
                sidecar.backend,
                SidecarBackend::Claude | SidecarBackend::Provider
            ),
            "auto-select with no OAuth creds should pick Claude or the active provider"
        );
    }
    /// `auto` with only Claude credentials selects Claude.
    #[test]
    fn test_auto_backend_prefers_claude_without_openai() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
        let _openai = EnvVarGuard::unset("OPENAI_API_KEY");

        crate::auth::claude::upsert_account(crate::auth::claude::AnthropicAccount {
            label: "claude-1".to_string(),
            access: "claude-access".to_string(),
            refresh: "claude-refresh".to_string(),
            expires: 4_102_444_800_000,
            email: None,
            scopes: Vec::new(),
            subscription_type: None,
        })
        .expect("write Claude test auth");

        let sidecar = Sidecar::with_configured_model(None, None);
        assert_eq!(sidecar.backend, SidecarBackend::Claude);
        assert_eq!(sidecar.model, SIDECAR_CLAUDE_MODEL);
        crate::auth::claude::set_active_account_override(None);
    }
    /// Whitespace in `memory_sidecar_backend` is trimmed so `" provider "` is
    /// treated the same as `"provider"`.
    #[test]
    fn test_backend_selection_trims_whitespace() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
        let _openai = EnvVarGuard::unset("OPENAI_API_KEY");

        crate::provider::set_active_provider(std::sync::Arc::new(StubProvider {
            name: "gemini",
            reply: "ok".to_string(),
        }));

        let sidecar = Sidecar::with_configured_model(None, Some("  provider  ".to_string()));
        assert_eq!(
            sidecar.backend,
            SidecarBackend::Provider,
            "backend value must be trimmed before matching"
        );
    }
    /// Provider stub that records the model passed to `set_model` so tests can
    /// verify the sidecar's `memory_model` override reaches the provider. Uses a
    /// shared `Arc<Mutex<...>>` so the recording survives across `fork()`.
    struct SetModelRecordingProvider {
        name: &'static str,
        reply: String,
        set_model_calls: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    }

    #[async_trait::async_trait]
    impl crate::provider::Provider for SetModelRecordingProvider {
        async fn complete(
            &self,
            _messages: &[crate::message::Message],
            _tools: &[crate::message::ToolDefinition],
            _system: &str,
            _resume_session_id: Option<&str>,
        ) -> Result<crate::provider::EventStream> {
            let reply = self.reply.clone();
            let stream = futures::stream::once(async move {
                Ok(jcode_message_types::StreamEvent::TextDelta(reply))
            });
            Ok(Box::pin(stream))
        }

        fn name(&self) -> &str {
            self.name
        }

        fn model(&self) -> String {
            format!("{}-model", self.name)
        }

        fn set_model(&self, model: &str) -> Result<()> {
            self.set_model_calls.lock().unwrap().push(model.to_string());
            Ok(())
        }

        fn fork(&self) -> std::sync::Arc<dyn crate::provider::Provider> {
            std::sync::Arc::new(SetModelRecordingProvider {
                name: self.name,
                reply: self.reply.clone(),
                set_model_calls: self.set_model_calls.clone(),
            })
        }
    }

    /// The `provider` backend must call `set_model` on the forked provider when
    /// `memory_model` is explicitly configured, so the configured model is
    /// actually used instead of the provider's default.
    #[test]
    fn sidecar_provider_backend_applies_memory_model_via_set_model() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
        let _openai = EnvVarGuard::unset("OPENAI_API_KEY");

        let recorder = std::sync::Arc::new(SetModelRecordingProvider {
            name: "gemini",
            reply: "ok".to_string(),
            set_model_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
        });
        crate::provider::set_active_provider(recorder.clone());

        let sidecar = Sidecar::with_configured_model(
            Some("my-pinned-model".to_string()),
            Some("provider".to_string()),
        );
        assert_eq!(sidecar.backend, SidecarBackend::Provider);
        assert_eq!(
            sidecar.provider_model_override.as_deref(),
            Some("my-pinned-model")
        );

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _ = rt
            .block_on(sidecar.complete("sys", "user"))
            .expect("provider-backed completion should succeed");

        // The forked provider must have received set_model("my-pinned-model").
        let calls = recorder.set_model_calls.lock().unwrap();
        assert!(
            calls.iter().any(|m| m == "my-pinned-model"),
            "set_model must be called with the configured memory_model; got: {:?}",
            *calls
        );
    }
    /// When `memory_model` is NOT set, the `provider` backend must NOT call
    /// `set_model` at all (the provider keeps its own default model).
    #[test]
    fn sidecar_provider_backend_skips_set_model_without_memory_model() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());
        let _openai = EnvVarGuard::unset("OPENAI_API_KEY");

        let recorder = std::sync::Arc::new(SetModelRecordingProvider {
            name: "gemini",
            reply: "ok".to_string(),
            set_model_calls: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
        });
        crate::provider::set_active_provider(recorder.clone());

        let sidecar = Sidecar::with_configured_model(None, Some("provider".to_string()));
        assert_eq!(sidecar.backend, SidecarBackend::Provider);
        assert_eq!(sidecar.provider_model_override, None);

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _ = rt
            .block_on(sidecar.complete("sys", "user"))
            .expect("provider-backed completion should succeed");

        let calls = recorder.set_model_calls.lock().unwrap();
        assert!(
            calls.is_empty(),
            "set_model must NOT be called when memory_model is unset; got: {:?}",
            *calls
        );
    }

    /// A sidecar holding a fork of the main provider must not be able to move
    /// the main provider's model: `complete_via_provider` applies the
    /// `memory_model` override via `set_model` on its forked handle, and a
    /// runtime that keeps its model behind a shared `Arc<RwLock<String>>`
    /// (Gemini, Copilot) would otherwise drag the main conversation onto the
    /// sidecar model. The fork contract must isolate model state.
    #[test]
    fn sidecar_set_model_does_not_change_main_provider_model() {
        use crate::provider::Provider as _;
        /// Runtime whose `fork` either shares the model lock with its parent
        /// (pre-fix behavior) or isolates it (post-fix), controlled by a flag.
        struct SharedLockRuntime {
            model: std::sync::Arc<std::sync::RwLock<String>>,
            isolate_on_fork: bool,
        }
        #[async_trait::async_trait]
        impl crate::provider::Provider for SharedLockRuntime {
            async fn complete(
                &self,
                _messages: &[crate::message::Message],
                _tools: &[crate::message::ToolDefinition],
                _system: &str,
                _resume_session_id: Option<&str>,
            ) -> Result<crate::provider::EventStream> {
                anyhow::bail!("no network in tests")
            }

            async fn complete_simple_with_usage(
                &self,
                _prompt: &str,
                _system: &str,
            ) -> Result<(String, jcode_provider_core::SimpleCompletionUsage)> {
                Ok((
                    "ok".to_string(),
                    jcode_provider_core::SimpleCompletionUsage::default(),
                ))
            }

            fn name(&self) -> &str {
                "shared-lock"
            }

            fn model(&self) -> String {
                self.model.read().unwrap().clone()
            }

            fn set_model(&self, model: &str) -> Result<()> {
                *self.model.write().unwrap() = model.to_string();
                Ok(())
            }

            fn fork(&self) -> std::sync::Arc<dyn crate::provider::Provider> {
                std::sync::Arc::new(SharedLockRuntime {
                    model: if self.isolate_on_fork {
                        std::sync::Arc::new(std::sync::RwLock::new(self.model()))
                    } else {
                        std::sync::Arc::clone(&self.model)
                    },
                    isolate_on_fork: self.isolate_on_fork,
                })
            }
        }
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::TempDir::new().expect("create temp jcode home");
        let _home = EnvVarGuard::set_path("JCODE_HOME", temp.path());

        let main = std::sync::Arc::new(SharedLockRuntime {
            model: std::sync::Arc::new(std::sync::RwLock::new("main-model".to_string())),
            isolate_on_fork: true,
        });
        crate::provider::set_active_provider(main.clone());

        let sidecar = Sidecar::with_configured_model(
            Some("sidecar-memory-model".to_string()),
            Some("provider".to_string()),
        );
        assert_eq!(sidecar.backend, SidecarBackend::Provider);
        assert_eq!(
            sidecar.provider_model_override.as_deref(),
            Some("sidecar-memory-model")
        );

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _ = rt
            .block_on(sidecar.complete("sys", "user"))
            .expect("provider-backed completion should succeed");

        assert_eq!(
            main.model(),
            "main-model",
            "sidecar set_model must not change the main provider's model"
        );
    }
}
