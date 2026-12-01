//! Purpose: Project daemon model catalog snapshots into ACP session state.
//! Invariants: Missing catalog fields preserve prior selections while explicit model changes clear stale routes.
//! Outbound module/file tree:
//! src/cli/acp/model_state.rs
//! ├── src/cli/acp.rs
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! src/cli/acp/model_state.rs
//! └── src/cli/acp.rs
use super::*;
pub(super) fn apply_model_catalog(
    state: &mut SessionUiState,
    provider: Option<String>,
    model: Option<String>,
    models: Vec<String>,
    routes: Vec<crate::provider::ModelRoute>,
    effort: Option<String>,
) {
    let provider_changed = provider
        .as_ref()
        .is_some_and(|p| state.provider_name.as_ref() != Some(p));
    if model
        .as_ref()
        .is_some_and(|m| state.model.as_ref() != Some(m))
        || provider_changed
    {
        state.selected_route = None;
    }
    if provider.is_some() {
        state.provider_name = provider;
    }
    if model.is_some() {
        state.model = model;
    }
    state.available_models = models;
    // The daemon strips routes from catalogs too large to broadcast. Like the TUI,
    // keep the routes this session knows until the provider changes.
    if !routes.is_empty() || provider_changed {
        state.available_model_routes = routes;
    }
    if effort.is_some() {
        state.reasoning_effort = effort;
    }
}
pub(super) fn apply_catalog(state: &mut SessionUiState, event: ServerEvent) {
    if let ServerEvent::History {
        provider_name,
        provider_model,
        available_models,
        available_model_routes,
        reasoning_effort,
        ..
    } = event
    {
        apply_model_catalog(
            state,
            provider_name,
            provider_model,
            available_models,
            available_model_routes,
            reasoning_effort,
        );
    }
}
impl SessionUiState {
    pub(super) fn apply_model_event(&mut self, event: &ServerEvent) -> bool {
        match event {
            ServerEvent::AvailableModelsUpdated {
                provider_name,
                provider_model,
                available_models,
                available_model_routes,
            } => {
                apply_model_catalog(
                    self,
                    provider_name.clone(),
                    provider_model.clone(),
                    available_models.clone(),
                    available_model_routes.clone(),
                    None,
                );
                true
            }
            ServerEvent::ModelChanged {
                model,
                provider_name,
                error: None,
                reasoning_effort,
                ..
            } => {
                self.selected_route = None;
                self.model = Some(model.clone());
                if provider_name.is_some() {
                    self.provider_name = provider_name.clone();
                }
                self.reasoning_effort = reasoning_effort.clone();
                true
            }
            _ => false,
        }
    }
    pub(super) fn from_history_fields(
        provider_name: Option<String>,
        provider_model: Option<String>,
        available_models: Vec<String>,
        available_model_routes: Vec<crate::provider::ModelRoute>,
        reasoning_effort: Option<String>,
    ) -> Self {
        Self {
            provider_name,
            model: provider_model,
            available_models,
            available_model_routes,
            reasoning_effort,
            ..Default::default()
        }
    }
    pub(super) fn context_limit(&self) -> u64 {
        self.model
            .as_deref()
            .and_then(|model| {
                crate::provider::context_limit_for_model_with_provider(
                    model,
                    self.provider_name.as_deref(),
                )
            })
            .unwrap_or(crate::provider::DEFAULT_CONTEXT_LIMIT) as u64
    }
}
