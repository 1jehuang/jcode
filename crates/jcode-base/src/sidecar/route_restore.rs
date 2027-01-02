//! Session-route restore helpers for the memory sidecar provider fork.
//! Extracted from `sidecar.rs` (oversized-tracked) to keep that file within
//! its size budget. (Greptile 4835853556)

use super::{DEFAULT_MAX_TOKENS, SidecarBackend};
use std::sync::Arc;

impl super::Sidecar {
    /// Fork the active provider and restore the session's route; `provider`
    /// backends must dispatch on the session's provider, not the daemon's
    /// startup one. (Greptile 4835853556)
    ///
    /// `session_model` is the session's chosen model (`session.model`), not the
    /// daemon fork's: clients get separate provider forks, so the daemon's
    /// current model can differ. Passing the fork's model here would route
    /// extraction through the session's route but request the daemon's model.
    pub(super) fn fork_with_session_route(
        session_route: Option<(&str, &str)>,
        session_model: Option<&str>,
    ) -> Option<Arc<dyn crate::provider::Provider>> {
        let provider = crate::provider::active_provider_fork()?;
        let Some((key, method)) = session_route else {
            return Some(provider);
        };
        // Fall back to the fork's model only when the session never pinned
        // one; a session without a model cannot invent a better choice.
        let model = session_model
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| provider.model());
        let request = crate::provider::MultiProvider::model_switch_request_for_session_route(
            &model,
            Some(key),
            Some(method),
        );
        if request.is_empty() {
            return Some(provider);
        }
        if crate::provider::set_model_with_auth_refresh(provider.as_ref(), &request).is_ok() {
            // Keep the restored provider: set_model mutates this fork in place
            // (swapping its internal runtimes and active-provider flag), and
            // reforking from the global registry would replay the daemon's
            // startup route, losing the session route just restored. With an
            // explicit `provider` backend and no memory-model override,
            // `complete_via_provider` only re-applies the override, so nothing
            // else would restore the session route.
            return Some(provider);
        }
        Some(provider)
    }

    pub fn for_session(session: &crate::session::Session) -> Self {
        // The Alt+M session marker wins over the `/agents memory` override and
        // the config default; an empty marker means "nothing marked here" and
        // falls through to the override chain unchanged.
        let marked = session
            .memory_model
            .as_deref()
            .and_then(|model| (!model.trim().is_empty()).then(|| model.to_string()));
        let model = marked.or_else(|| {
            session
                .effective_agent_model("memory", crate::config::Config::load().agents.memory_model)
        });
        // The global TUI marker (Alt+M) is the last model-level fallback so a
        // choice made in the picker also drives extraction here, matching
        // `sidecar_for_memory`'s priority. Without it, sessions with no
        // session-level marker or `/agents memory` override kept extracting on
        // the coordinator/auto-selected model despite the picker reporting a
        // successful mark. (Greptile 4307810523)
        let model = model.or_else(crate::memory::load_persisted_memory_model);
        let inherit = model.as_deref() == Some("inherit");
        let model = if inherit {
            session.model.clone()
        } else {
            model
        };
        // An explicit memory_sidecar_backend wins over the marked-model
        // provider route: resolve it first so `copilot:...`-style markers
        // cannot bypass a forced `openai`/`claude`/`provider` backend.
        let cfg = &crate::config::config().agents;
        let explicit_backend =
            cfg.memory_sidecar_backend
                .as_deref()
                .map(str::trim)
                .filter(|backend| {
                    matches!(
                        backend.to_ascii_lowercase().as_str(),
                        "provider" | "openai" | "claude"
                    )
                });
        if let Some(backend) = explicit_backend {
            // Dedicated OpenAI/Claude clients take a bare API model, so strip
            // the transport route prefix an Alt+M choice may carry
            // (`openai-api:gpt-5.5`). The provider backend keeps routed
            // names for set_model dispatch. (Greptile 4818206252)
            let model = if backend.eq_ignore_ascii_case("provider") {
                model
            } else {
                model.map(|model| {
                    model
                        .split_once(':')
                        .map(|(_, id)| id.to_string())
                        .unwrap_or(model)
                })
            };
            return Self::with_session_memory_model_routed(
                model,
                cfg.memory_sidecar_backend.clone(),
                None,
                session
                    .provider_key
                    .as_deref()
                    .zip(session.route_api_method.as_deref()),
                session.model.as_deref(),
            );
        }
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
                return Self {
                    client: crate::provider::shared_http_client(),
                    model: provider.model(),
                    max_tokens: DEFAULT_MAX_TOKENS,
                    backend: SidecarBackend::Provider,
                    provider: Some(provider),
                    reasoning_override: None,
                    provider_model_override: None,
                    dormant: false,
                    forced_backend: false,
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
        let cfg = &crate::config::config().agents;
        Self::with_session_memory_model(model, cfg.memory_sidecar_backend.clone(), None)
    }
}
