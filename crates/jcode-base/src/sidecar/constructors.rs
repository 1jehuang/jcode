//! Sidecar construction: backend auto-selection and the configured
//! model/effort wiring for the memory extraction client.

use super::effort::normalized_memory_effort;
use super::{DEFAULT_MAX_TOKENS, Sidecar, SidecarBackend};
use std::sync::Arc;

impl Sidecar {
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
    pub(super) fn auto_select_backend() -> (
        SidecarBackend,
        String,
        Option<Arc<dyn crate::provider::Provider>>,
    ) {
        if crate::auth::codex::load_credentials().is_ok() {
            (
                SidecarBackend::OpenAI,
                super::SIDECAR_OPENAI_MODEL.to_string(),
                None,
            )
        } else if crate::auth::claude::load_credentials().is_ok() {
            (
                SidecarBackend::Claude,
                super::SIDECAR_CLAUDE_MODEL.to_string(),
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
                super::SIDECAR_CLAUDE_MODEL.to_string(),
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
    /// Re-evaluated live (reads credentials/provider state on each call) so that
    /// adding or removing a login is reflected without a restart. This is the
    /// signal the memory system uses to decide whether the LLM precision judge
    /// can run; if it returns `false`, memory's sidecar mode is treated as
    /// unavailable rather than silently degrading to the no-LLM path.
    pub fn llm_backend_available() -> bool {
        crate::auth::codex::load_credentials().is_ok()
            || crate::auth::claude::load_credentials().is_ok()
            || crate::provider::active_provider_fork().is_some()
    }

    /// Create a new sidecar client, auto-selecting the best available backend.
    /// Prefers OpenAI (GPT-5.6 Luna with no reasoning) if creds exist, falls back to Claude.
    pub fn new() -> Self {
        let configured_model = crate::config::config().agents.memory_model.clone();
        // Provider-specific effort IDs stay intact until the selected transport validates them.
        let configured_effort =
            normalized_memory_effort(crate::config::config().agents.memory_effort.clone());
        Self::with_configured_model(configured_model, configured_effort)
    }

    pub fn for_session(session: &crate::session::Session) -> Self {
        let model = session
            .effective_agent_model("memory", crate::config::Config::load().agents.memory_model);
        let inherit = model.as_deref() == Some("inherit");
        let model = if inherit {
            session.model.clone()
        } else {
            model
        };
        // Read the configured effort up front: the provider fork branch below
        // returns early, and skipping this read there meant `for_session`
        // ignored `agents.memory_effort` whenever a live provider could serve
        // the configured model. The fork pin happens after the fork's model is
        // selected, so `set_model_with_auth_refresh` never clobbers the effort.
        let configured_effort =
            normalized_memory_effort(crate::config::Config::load().agents.memory_effort);
        if let Some(model) = model.as_deref()
            && let Some(provider) = crate::provider::active_provider_fork()
        {
            let request = if inherit {
                crate::provider::MultiProvider::model_switch_request_for_session_route(
                    model,
                    session.provider_key.as_deref(),
                    session.route_api_method.as_deref(),
                )
            } else {
                model.to_string()
            };
            if crate::provider::set_model_with_auth_refresh(provider.as_ref(), &request).is_ok() {
                // The fork is independent of the main agent (per the Provider
                // fork contract), so pinning `agents.memory_effort` on it
                // never disturbs the user's live session effort. Providers
                // without an effort knob reject; keep their default.
                if let Some(effort) = configured_effort.as_deref()
                    && let Err(err) = provider.set_reasoning_effort(effort)
                {
                    crate::logging::warn(&format!(
                        "Ignoring memory effort '{effort}' for provider sidecar: {err}"
                    ));
                }
                return Self {
                    client: crate::provider::shared_http_client(),
                    model: provider.model(),
                    max_tokens: DEFAULT_MAX_TOKENS,
                    backend: SidecarBackend::Provider,
                    provider: Some(provider),
                    reasoning_override: configured_effort,
                };
            }
        }
        // No live routing provider: retain extraction auto-selection as fallback
        // for unsupported coordinator models and strip transport prefixes for
        // the dedicated OpenAI/Claude clients.
        let model = model.map(|model| {
            model
                .split_once(':')
                .map(|(_, id)| id.to_string())
                .unwrap_or(model)
        });
        Self::with_configured_model(model, configured_effort)
    }

    pub(super) fn with_configured_model(
        configured_model: Option<String>,
        configured_effort: Option<String>,
    ) -> Self {
        let (backend, model, provider) = if let Some(model) = configured_model {
            match crate::provider::provider_for_model(&model) {
                Some("openai") => (SidecarBackend::OpenAI, model, None),
                Some("claude") => (SidecarBackend::Claude, model, None),
                _ => {
                    crate::logging::warn(&format!(
                        "Ignoring unsupported memory sidecar model override '{}'; expected an OpenAI or Claude model",
                        model
                    ));
                    Self::auto_select_backend()
                }
            }
        } else {
            Self::auto_select_backend()
        };

        Self {
            client: crate::provider::shared_http_client(),
            model,
            max_tokens: DEFAULT_MAX_TOKENS,
            backend,
            provider: provider.inspect(|fork| {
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
            }),
            // `agents.memory_effort` pins the reasoning effort on the OpenAI
            // sidecar path; the Claude path derives its thinking budget from
            // it per request (see `claude_reasoning_parts`).
            reasoning_override: configured_effort,
        }
    }
}
