use crate::protocol::{AuthChanged, CatalogNamespace, RuntimeProviderKey};
use crate::provider::activation::{ProviderActivation, RuntimeProviderId};
use crate::provider::{ModelRoute, copilot::selectable_route};
use jcode_provider_core::ActiveProvider;

use jcode_provider_core::model_routing_policy::{self, normalize_model_for_preference};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuthActivationRequest {
    pub legacy_provider_hint: Option<String>,
    pub auth: Option<AuthChanged>,
}

impl AuthActivationRequest {
    pub fn new(legacy_provider_hint: Option<String>, auth: Option<AuthChanged>) -> Self {
        Self {
            legacy_provider_hint,
            auth,
        }
    }

    pub fn provider_id(&self) -> Option<String> {
        self.auth
            .as_ref()
            .map(|auth| auth.provider.as_str().to_string())
            .or_else(|| self.legacy_provider_hint.clone())
            .and_then(|provider| {
                normalized_auth_provider_id(Some(provider.as_str())).map(str::to_string)
            })
    }

    pub fn expected_runtime(&self) -> Option<&RuntimeProviderKey> {
        self.auth
            .as_ref()
            .and_then(|auth| auth.expected_runtime.as_ref())
    }

    pub fn expected_catalog_namespace(&self) -> Option<&CatalogNamespace> {
        self.auth
            .as_ref()
            .and_then(|auth| auth.expected_catalog_namespace.as_ref())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuthActivationResult {
    pub provider_id: Option<String>,
    pub provider_label: Option<String>,
    pub activated_model: Option<String>,
    pub expected_runtime: Option<String>,
    pub expected_catalog_namespace: Option<String>,
}

impl AuthActivationResult {
    pub fn model_switch_request(&self, current_provider_name: &str, model: &str) -> String {
        model_switch_request_for_provider_id(
            self.provider_id.as_deref(),
            current_provider_name,
            model,
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthCatalogInvariantReport {
    pub applicable: bool,
    pub provider_id: Option<String>,
    pub provider_label: Option<String>,
    pub selectable_provider_routes: usize,
    pub selected_model: Option<String>,
    pub selected_model_matches_provider_route: bool,
    pub route_sample: Vec<String>,
}

impl AuthCatalogInvariantReport {
    pub fn ok(&self) -> bool {
        !self.applicable
            || (self.selectable_provider_routes > 0 && self.selected_model_matches_provider_route)
    }

    pub fn warning_message(&self) -> Option<String> {
        if self.ok() {
            return None;
        }

        let provider = self
            .provider_label
            .as_deref()
            .or(self.provider_id.as_deref())
            .unwrap_or("provider");
        let selected = self.selected_model.as_deref().unwrap_or("none");
        let sample = if self.route_sample.is_empty() {
            "none".to_string()
        } else {
            self.route_sample.join(", ")
        };
        Some(format!(
            "\n\n**Auth Model Catalog Warning**\n\nExpected selectable {provider} model routes after auth, but found {} matching route(s). Selected model: `{selected}`. Matching route sample: {sample}.",
            self.selectable_provider_routes
        ))
    }
}

/// Picker rows may carry a routing prefix while the selected runtime reports
/// the upstream model ID. Accept a prefix only if the typed route reproduces
/// it, never by stripping arbitrary tags from private or Bedrock model IDs.
fn route_has_model(route: &ModelRoute, model: &str) -> bool {
    if route.model == model {
        return true;
    }
    if model
        .split_once(':')
        .is_some_and(|(_, id)| id == route.model)
    {
        return crate::provider::RouteSelection::from_model_route(route).routed_model_spec()
            == model;
    }
    if route
        .model
        .split_once(':')
        .is_some_and(|(_, id)| id == model)
    {
        let mut selection = crate::provider::RouteSelection::from_model_route(route);
        selection.model = model.to_owned();
        return selection.routed_model_spec() == route.model;
    }
    false
}

pub fn validate_catalog_invariants(
    activation: &AuthActivationResult,
    selected_model: Option<&str>,
    routes: &[ModelRoute],
) -> AuthCatalogInvariantReport {
    let provider_id = activation.provider_id.clone();
    let provider_label = activation.provider_label.clone();
    let applicable = provider_id.is_some() || provider_label.is_some();
    let selected_model = selected_model
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .map(ToString::to_string);

    let matching_routes = routes
        .iter()
        .filter(|route| selectable_route(route) && route_matches_activation(route, activation))
        .collect::<Vec<_>>();
    let selected_model_matches_provider_route = selected_model.as_ref().is_some_and(|selected| {
        matching_routes
            .iter()
            .any(|route| route_has_model(route, selected))
    });
    let route_sample = matching_routes
        .iter()
        .take(5)
        .map(|route| format!("`{}` via {}", route.model, route.api_method))
        .collect::<Vec<_>>();

    AuthCatalogInvariantReport {
        applicable,
        provider_id,
        provider_label,
        selectable_provider_routes: matching_routes.len(),
        selected_model,
        selected_model_matches_provider_route,
        route_sample,
    }
}

fn local_route_requires_selection(route: &ModelRoute) -> bool {
    let profile_id = crate::provider::MultiProvider::openai_compatible_profile_id_from_route(
        &route.api_method,
        &route.provider,
    )
    .unwrap_or(&route.api_method);
    crate::provider_catalog::local_model_requires_selection(profile_id, &route.model)
}

pub fn provider_model_to_select_after_auth(
    activation: &AuthActivationResult,
    selected_model: Option<&str>,
    routes: &[ModelRoute],
) -> Option<String> {
    let mut matching_routes = routes
        .iter()
        .filter(|route| selectable_route(route) && route_matches_activation(route, activation))
        .collect::<Vec<_>>();
    let selected_model = selected_model
        .map(str::trim)
        .filter(|model| !model.is_empty());
    if let Some(selected) = selected_model
        && let Some(current) = matching_routes
            .iter()
            .find(|route| route_has_model(route, selected))
    {
        // Keep an explicit choice, but a same-named model on another
        // provider is not permission to switch to Ollama Cloud.
        if local_route_requires_selection(current) {
            return None;
        }
        let same_model_wrong_route_exists = routes.iter().any(|route| {
            selectable_route(route)
                && route_has_model(route, selected)
                && !route_matches_activation(route, activation)
        });
        if same_model_wrong_route_exists {
            return Some(current.model.clone());
        }
        return None;
    }

    // This must also cover the activation hint and catalog-order fallback.
    matching_routes.retain(|route| !local_route_requires_selection(route));
    if matching_routes.is_empty() {
        return None;
    }

    // Pins above may explicitly opt into e.g. a global inference profile.
    // A login, in contrast, must not silently expand the user's geography.
    if activation.provider_id.as_deref() == Some("bedrock") {
        let region = crate::provider::bedrock::BedrockProvider::configured_region();
        matching_routes.retain(|route| {
            crate::provider::bedrock::BedrockProvider::is_default_model_eligible(
                &route.model,
                region.as_deref(),
            )
        });
    }

    // A built-in profile's activation hint can be older than a newly refreshed
    // snapshot. Only consider models available on this exact endpoint.
    if let Some(provider_id) = activation.provider_id.as_deref()
        && crate::provider_catalog::profile_uses_catalog_default(provider_id)
        && let Some(newest) = preferred_model_for_provider(
            provider_id,
            &matching_routes
                .iter()
                .map(|r| r.model.as_str())
                .collect::<Vec<_>>(),
        )
    {
        return Some(newest);
    }

    if let Some(activated_model) = activation
        .activated_model
        .as_deref()
        .map(str::trim)
        .filter(|model| !model.is_empty())
        && matching_routes
            .iter()
            .any(|route| route_has_model(route, activated_model))
    {
        return Some(activated_model.to_string());
    }

    // No usable current model and no activation-supplied model: fall back to the
    // best available route. Plain catalog order would pick whatever the live
    // catalog happened to list first (e.g. `claude-haiku-4-5-...` ahead of
    // `claude-opus-4-8`), so an Anthropic API-key login would auto-select Haiku
    // instead of the provider's flagship default. When the provider has a
    // curated flagship-first preference order, pick the highest-ranked matching
    // route; ties and unranked providers preserve catalog order.
    let orders = provider_preferred_model_orders(activation);
    if !orders.is_empty() {
        // 1. Rank both bundled and newly discovered general flagships.
        if let Some(newer) = newest_frontier_release(activation, &matching_routes) {
            return Some(newer);
        }
        // 2. Otherwise pick the best curated model by quality order.
        return matching_routes
            .iter()
            .min_by_key(|route| preferred_model_rank(orders, &route.model))
            .map(|route| route.model.clone());
    }

    matching_routes.first().map(|route| route.model.clone())
}

/// Reconcile a provider after auth while preserving an explicit configured
/// default when that model is available for the activated provider.
pub fn provider_model_to_select_after_auth_with_configured_default(
    activation: &AuthActivationResult,
    configured_model: Option<&str>,
    selected_model: Option<&str>,
    routes: &[ModelRoute],
) -> Option<String> {
    let configured_model = configured_model
        .map(str::trim)
        .filter(|model| !model.is_empty());
    // `config.provider.default_model` is persisted by the model picker as a
    // full model spec that may carry an explicit provider/credential prefix
    // (e.g. `claude-oauth:claude-sonnet-5`, issue: default model reverts to
    // Opus after /login or /refresh-model-list). Most rows use the bare ID,
    // so compare against the prefix-stripped form or this branch
    // never matches and silently falls through to the flagship-first
    // fallback below.
    let configured_bare = configured_model.map(|model| {
        // Keep tags on bare local IDs and strip only this profile's prefix.
        // A pin for a different transport must not authorize a cloud route.
        if let Some(profile @ ("ollama" | "lmstudio")) = activation.provider_id.as_deref() {
            return model
                .split_once(':')
                .filter(|(prefix, _)| prefix.eq_ignore_ascii_case(profile))
                .map_or(model, |(_, id)| id);
        }
        jcode_provider_core::selection::explicit_model_provider_prefix(model)
            .map(|(_, _, bare)| bare)
            .unwrap_or(model)
    });
    if let Some(configured) = configured_bare
        && routes.iter().any(|route| {
            selectable_route(route)
                && route_has_model(route, configured)
                && route_matches_activation(route, activation)
        })
        && selected_model.map(str::trim) != Some(configured)
    {
        return Some(configured.to_string());
    }

    provider_model_to_select_after_auth(activation, selected_model, routes)
}

/// Pick the strongest model among `models` for `provider_id`, using the same
/// flagship-first order and new-release auto-promotion as post-login
/// selection. Unlike [`provider_model_to_select_after_auth`] this does not
/// filter by route identity, so clients that already scoped the candidates to
/// one provider (Desktop's provider switcher, Copilot tier detection) can rank
/// them directly. Returns `None` when the provider has no curated order or no
/// candidate is recognized, so callers keep their own fallback.
pub fn preferred_model_for_provider(provider_id: &str, models: &[&str]) -> Option<String> {
    if let Some(ranked) = ranked_flagship_for_provider(provider_id, models) {
        return Some(ranked);
    }
    let provider_id = normalized_auth_provider_id(Some(provider_id))
        .map(str::to_string)
        .unwrap_or_else(|| provider_id.trim().to_ascii_lowercase());
    crate::provider_catalog::newest_eligible_profile_model(&provider_id, Some(models))
}

/// Curated-order part of [`preferred_model_for_provider`]: new-release
/// promotion, then flagship rank. `None` for providers without a curated
/// order or when nothing in `models` is recognized. Never consults catalogs,
/// so catalog code can call it without recursing.
pub fn ranked_flagship_for_provider(provider_id: &str, models: &[&str]) -> Option<String> {
    let provider_id = normalized_auth_provider_id(Some(provider_id))
        .map(str::to_string)
        .unwrap_or_else(|| provider_id.trim().to_ascii_lowercase());
    let activation = AuthActivationResult {
        provider_id: Some(provider_id.clone()),
        ..Default::default()
    };
    let routes: Vec<ModelRoute> = models
        .iter()
        .map(|model| ModelRoute {
            model: (*model).to_string(),
            provider: String::new(),
            api_method: provider_id.clone(),
            available: true,
            detail: String::new(),
            usage: None,
            cheapness: None,
        })
        .filter(selectable_route)
        .collect();
    let route_refs: Vec<&ModelRoute> = routes.iter().collect();
    if let Some(newer) = newest_frontier_release(&activation, &route_refs) {
        return Some(newer);
    }
    let orders = provider_preferred_model_orders(&activation);
    if !orders.is_empty() {
        return routes
            .iter()
            .filter(|route| preferred_model_rank(orders, &route.model) != usize::MAX)
            .min_by_key(|route| preferred_model_rank(orders, &route.model))
            .map(|route| route.model.clone());
    }
    None
}

/// The model a fresh session starts on for one provider login, before any
/// live catalog is fetched. `None` for providers Jcode cannot run (or that
/// need a catalog to name a model, such as OpenRouter).
pub fn default_model_for_provider(provider_id: &str) -> Option<&'static str> {
    match provider_id.trim().to_ascii_lowercase().as_str() {
        "claude" | "claude-api" | "anthropic" | "anthropic-api" => {
            Some(jcode_provider_core::DEFAULT_CLAUDE_MODEL)
        }
        "openai" | "openai-api" | "codex" => Some(jcode_provider_core::DEFAULT_OPENAI_MODEL),
        "copilot" => Some(crate::provider::copilot::DEFAULT_MODEL),
        "gemini" => Some(crate::provider::gemini::DEFAULT_MODEL),
        "antigravity" => Some(crate::provider::antigravity::DEFAULT_FALLBACK_MODEL),
        "cursor" => Some(crate::provider::cursor::DEFAULT_MODEL),
        _ => None,
    }
}

/// Cross-provider account switches must choose from the target login, not a
/// sibling's possibly more generous catalog. Older workers only expose a
/// single unqualified OAuth catalog. A same-provider switch keeps its model.
pub fn default_model_for_saved_account(
    provider_id: &str,
    label: &str,
    configured: Option<&str>,
    routes: &[ModelRoute],
) -> Option<String> {
    let method = match provider_id {
        "claude" => "claude-oauth",
        "openai" => "openai-oauth",
        _ => return None,
    };
    let target = format!("{method}@{label}");
    let scoped = routes.iter().any(|r| {
        r.api_method
            .split_once('@')
            .is_some_and(|(m, _)| m == method)
    });
    let catalog = if scoped { &target } else { method };
    let models: Vec<_> = routes
        .iter()
        .filter(|r| r.api_method == catalog && selectable_route(r))
        .map(|r| r.model.as_str())
        .collect();
    if models.is_empty() && routes.iter().any(|r| r.api_method == catalog) {
        return None;
    }
    let configured = configured.and_then(|spec| {
        if let Some((key, model)) = spec.trim().split_once(':')
            && jcode_provider_core::oauth_account_label(key).is_some()
        {
            return (key == target).then_some(model);
        }
        Some(spec)
    });
    let configured = super::account_pool::model_for_route(configured, method);
    let pinned = configured
        .as_deref()
        .and_then(|s| s.split_once(':'))
        .map(|(_, model)| model);
    pinned
        .filter(|m| !m.is_empty() && (models.is_empty() || models.contains(m)))
        .map(str::to_owned)
        .or_else(|| ranked_flagship_for_provider(provider_id, &models))
        .or_else(|| models.first().map(|m| (*m).to_owned()))
        .or_else(|| default_model_for_provider(provider_id).map(str::to_owned))
}

/// Predict the provider and model a first session will use once onboarding
/// finishes with these logins (already connected plus selected imports).
/// Mirrors the strongest-route choice the runtime applies after an import
/// ([`globally_preferred_default_route`]), so UIs can show the real identity
/// instead of asking the user to choose. Ties keep the caller's order.
/// Returns `(provider_id, model)`.
pub fn onboarding_default_selection(provider_ids: &[&str]) -> Option<(String, String)> {
    let routes: Vec<ModelRoute> = provider_ids
        .iter()
        .filter_map(|id| {
            default_model_for_provider(id).map(|model| ModelRoute {
                model: model.to_string(),
                provider: id.trim().to_string(),
                api_method: jcode_provider_core::AuthRoute::parse(id)
                    .map_or(id.trim(), |r| r.route_api_method())
                    .to_owned(),
                available: true,
                detail: String::new(),
                usage: None,
                cheapness: None,
            })
        })
        .collect();
    globally_preferred_default_route(&routes).map(|route| (route.provider, route.model))
}

/// Pick the strongest available route across every authenticated provider.
///
/// This is intentionally separate from [`provider_model_to_select_after_auth`],
/// which keeps normal re-authentication scoped to the provider that changed.
/// First-run onboarding can use this global selector after importing multiple
/// accounts. Returning the complete route preserves OAuth/API-key/profile
/// identity when the caller applies the selection.
pub fn globally_preferred_default_route(routes: &[ModelRoute]) -> Option<ModelRoute> {
    use jcode_provider_core::ModelRouteApiMethod::{
        AnthropicApiKey, ClaudeOAuth, OpenAIApiKey, OpenAIOAuth,
    };
    // Importing both credential types isn't permission to upgrade from a
    // subscription to metered requests when the catalogs differ or a login
    // is cooling down. Explicit picker and API-only routes remain available.
    let openai_login = routes.iter().any(|r| r.api_method_kind() == OpenAIOAuth);
    let claude_login = routes.iter().any(|r| r.api_method_kind() == ClaudeOAuth);
    let mut logins = std::collections::HashMap::<&str, Vec<(usize, &ModelRoute)>>::new();
    let region = std::cell::OnceCell::new();
    for (index, route) in routes.iter().enumerate() {
        if !selectable_route(route)
            || !crate::provider::is_listable_model_name(&route.model)
            || local_route_requires_selection(route)
        {
            continue;
        }
        match route.api_method_kind() {
            OpenAIApiKey if openai_login => continue,
            AnthropicApiKey if claude_login => continue,
            jcode_provider_core::ModelRouteApiMethod::Bedrock => {
                use crate::provider::bedrock::BedrockProvider;
                let region = region.get_or_init(BedrockProvider::configured_region);
                if !BedrockProvider::is_default_model_eligible(&route.model, region.as_deref()) {
                    continue;
                }
            }
            _ => {}
        }
        logins
            .entry(&route.api_method)
            .or_default()
            .push((index, route));
    }

    // Rank *within* each login first. The cross-vendor order alone knows
    // nothing about e.g. Gemini Pro vs Flash or a proxy's release timestamps.
    logins
        .into_values()
        .filter_map(|group| {
            let first = group[0].1;
            let provider = match first.api_method_kind() {
                ClaudeOAuth => Some("claude".to_owned()),
                OpenAIOAuth => Some("openai".to_owned()),
                _ => jcode_provider_core::route_pool_key_for_provider(
                    &first.api_method,
                    &first.provider,
                ),
            };
            if let Some(provider) = provider {
                let models: Vec<_> = group.iter().map(|(_, r)| r.model.as_str()).collect();
                if let Some(winner) = preferred_model_for_provider(&provider, &models) {
                    return group.into_iter().find(|(_, r)| r.model == winner);
                }
            }
            group
                .into_iter()
                .min_by_key(|(_, route)| globally_preferred_model_rank(&route.model))
        })
        .min_by_key(|(catalog_index, route)| {
            (globally_preferred_model_rank(&route.model), *catalog_index)
        })
        .map(|(_, route)| route.clone())
}

fn globally_preferred_model_rank(model: &str) -> (u8, usize) {
    let normalized = normalize_model_for_preference(model);
    let generation = jcode_provider_core::model_generation_rank(model);
    // Keep the existing cross-provider preference (Sol 5.6 or newer, then
    // Claude, then older GPTs), but never pin a particular release to the
    // top of its family. This also works when the newest login is unavailable.
    if generation != usize::MAX {
        if normalized.starts_with("claude-") {
            return (1, generation);
        }
        if normalized.starts_with("gpt-") {
            let preferred = model_routing_policy::parse_gpt_frontier_version(&normalized)
                .is_some_and(|v| version_cmp(&v, &[5, 6]).is_gt())
                || matches!(normalized.as_str(), "gpt-5.6-sol" | "gpt-5.6");
            return (if preferred { 0 } else { 2 }, generation);
        }
    }
    // Unknown provider families retain catalog order as the final fallback.
    (3, usize::MAX)
}

/// Curated flagship-first order for Bedrock-hosted models. Bedrock ids carry a
/// vendor prefix (`anthropic.claude-opus-4-...`, `us.anthropic.claude-...`) which
/// `normalize_model_for_preference` strips before matching,
/// so the bare canonical ids here line up with the live route ids. Claude Opus
/// is the flagship, then Sonnet, then Nova/Llama/Mistral, then Haiku/cheap.
const ALL_BEDROCK_MODELS: &[&str] = &[
    "claude-opus-4",
    "claude-sonnet-4",
    "claude-3-7-sonnet",
    "claude-3-5-sonnet",
    "amazon.nova-pro",
    "meta.llama3-1-405b-instruct",
    "mistral.mistral-large",
    "claude-3-5-haiku",
    "amazon.nova-lite",
    "amazon.nova-micro",
];

/// Curated flagship-first order for Antigravity OAuth.
/// `gemini-4-neon-low` is the default Antigravity model, ahead of higher-effort
/// Neon variants and legacy Gemini 3/2.5 models.
const ALL_ANTIGRAVITY_MODELS: &[&str] = &[
    "gemini-4-neon-low",
    "gemini-4-neon-medium",
    "gemini-4-neon-high",
    "gemini-4-neon-xhigh",
    "gemini-4-hydrogen-low",
    "gemini-4-hydrogen-medium",
    "gemini-4-hydrogen-high",
    "gemini-4-argon-low",
    "gemini-4-argon-medium",
    "gemini-4-argon-high",
];

/// Curated flagship-first order for Gemini (Code Assist OAuth + Gemini API).
/// `pro` is Gemini's flagship tier and `flash`/`lite` are the cheaper tiers, so
/// (unlike Claude/OpenAI) `pro` must NOT be treated as a non-flagship marker for
/// this family. Listed newest-and-strongest first.
const ALL_GEMINI_MODELS: &[&str] = &[
    "gemini-3.1-pro",
    "gemini-3-pro",
    "gemini-2.5-pro",
    "gemini-1.5-pro",
    "gemini-3-flash",
    "gemini-2.5-flash",
    "gemini-2.0-flash",
    "gemini-1.5-flash",
];

/// Curated flagship-first order for Grok (subscription and key). Newer
/// bare `grok-N.M` releases auto-promote via [`frontier_families`]; `code`/
/// `fast` variants never do.
const ALL_GROK_MODELS: &[&str] = &["grok-4.7", "grok-4.6", "grok-4.5", "grok-code-fast-1"];

/// Flagship-first preference tiers used only to break ties when falling back to
/// an arbitrary matching route after a login. Each inner slice is one curated
/// family ordered best-first; earlier families outrank later ones. Returns an
/// empty slice for providers without a curated order (local OpenAI-compatible,
/// etc.), which can still use their endpoint's release timestamps.
///
/// Copilot and Cursor proxy Claude/OpenAI models under their bare canonical ids
/// (`copilot:claude-opus-4-8`), so they share the same "catalog lists the cheap
/// model first" hazard as a direct login and get the combined Claude+OpenAI
/// order. The Claude/OpenAI subscription default bias mirrors jcode's global
/// default model. Bedrock/Azure/Gemini/Antigravity are native hosted catalogs
/// whose route lists are often ordered oldest-first, so they get an explicit
/// curated order too.
fn provider_preferred_model_orders(
    activation: &AuthActivationResult,
) -> &'static [&'static [&'static str]] {
    match activation.provider_id.as_deref() {
        Some("claude") | Some("claude-api") => &[crate::provider::ALL_CLAUDE_MODELS],
        Some("openai") | Some("openai-api") => &[crate::provider::ALL_OPENAI_MODELS],
        // OpenRouter also proxies both families (`anthropic/claude-opus-5.5`,
        // `openai/gpt-6-astra`); the vendor prefix is stripped before ranking.
        Some("cursor") => &[
            &[crate::provider::cursor::DEFAULT_MODEL],
            crate::provider::ALL_CLAUDE_MODELS,
            crate::provider::ALL_OPENAI_MODELS,
        ],
        Some("copilot") | Some("openrouter") => &[
            crate::provider::ALL_CLAUDE_MODELS,
            crate::provider::ALL_OPENAI_MODELS,
        ],
        Some("grok-build" | "xai") => &[ALL_GROK_MODELS],
        Some("bedrock") => &[ALL_BEDROCK_MODELS],
        // Azure hosts the OpenAI family.
        Some("azure-openai") => &[crate::provider::ALL_OPENAI_MODELS],
        // Gemini (Code Assist OAuth) serves Gemini models; Antigravity defaults
        // to Gemini 4 Neon Low and falls back to the general Gemini order when
        // an account only exposes legacy Gemini 3/2.5 models.
        Some("gemini" | "gemini-api") => &[ALL_GEMINI_MODELS],
        Some("antigravity") => &[ALL_ANTIGRAVITY_MODELS, ALL_GEMINI_MODELS],
        _ => &[],
    }
}

/// Rank a (possibly date-suffixed) catalog model id against flagship-first
/// preference tiers. Lower is more preferred: an earlier family tier always
/// outranks a later one, and within a tier the curated position decides.
/// Unknown models sort last so they only win when nothing curated matches.
fn preferred_model_rank(orders: &[&'static [&'static str]], model: &str) -> usize {
    normalized_model_rank(orders, &normalize_model_for_preference(model))
}

fn normalized_model_rank(orders: &[&'static [&'static str]], normalized: &str) -> usize {
    const TIER_STRIDE: usize = 10_000;
    for (tier, order) in orders.iter().enumerate() {
        if let Some(position) = normalized_preference_order(order)
            .iter()
            .position(|candidate| candidate == normalized)
        {
            return tier * TIER_STRIDE + position;
        }
    }
    usize::MAX
}

/// `order` with every id passed through [`normalize_model_for_preference`],
/// memoized per curated list. Ranking a catalog compares every catalog model
/// against every curated id; re-normalizing the curated side each time made a
/// single OpenRouter catalog ranking cost ~80ms (it runs on every new session).
/// Curated orders are `&'static` constants, so the slice address identifies
/// them.
fn normalized_preference_order(order: &'static [&'static str]) -> std::sync::Arc<Vec<String>> {
    type OrderCache =
        std::sync::Mutex<std::collections::HashMap<(usize, usize), std::sync::Arc<Vec<String>>>>;
    static CACHE: std::sync::LazyLock<OrderCache> = std::sync::LazyLock::new(Default::default);
    let key = (order.as_ptr() as usize, order.len());
    if let Ok(cache) = CACHE.lock()
        && let Some(hit) = cache.get(&key)
    {
        return hit.clone();
    }
    let normalized = std::sync::Arc::new(
        order
            .iter()
            .map(|candidate| normalize_model_for_preference(candidate))
            .collect::<Vec<_>>(),
    );
    if let Ok(mut cache) = CACHE.lock() {
        cache.insert(key, normalized.clone());
    }
    normalized
}

/// A parsed "frontier flagship" model id: its family prefix (e.g. `claude-opus`
/// or `gpt`) plus an ordered version vector parsed from the trailing numeric
/// components, used to compare releases within a family.
///
/// Only general flagship ids parse successfully, including named GPT profiles.
/// Ids carrying a cheaper or specialized tier word (`mini`, `nano`, `haiku`,
/// `flash`, `codex`, `pro`,
/// `chat`, ...) are rejected so a new cheap/specialized model never auto-promotes
/// over the flagship.
#[cfg(test)]
struct FrontierModel {
    family: String,
    version: Vec<u64>,
}

/// One frontier-eligible family: the canonical id prefix to match (after
/// [`normalize_model_for_preference`]) and, optionally, a required flagship tier
/// token that must be present (e.g. Gemini's `pro`). When `flagship_token` is
/// `Some`, version parsing ignores that token and rejects any *other* trailing
/// word. The other families require numeric releases, except for general GPT
/// profiles recognized by the shared routing policy.
#[derive(Clone, Copy)]
struct FrontierFamily {
    prefix: &'static str,
    flagship_token: Option<&'static str>,
}

/// Family descriptors eligible for frontier auto-promotion per provider. Only the
/// strongest family per provider is listed (Claude Opus, GPT base, Gemini Pro) so
/// we never auto-promote a cheaper family/tier over the curated flagship.
fn frontier_families(activation: &AuthActivationResult) -> &'static [FrontierFamily] {
    const FABLE: FrontierFamily = FrontierFamily {
        prefix: "claude-fable",
        flagship_token: None,
    };
    const CLAUDE: FrontierFamily = FrontierFamily {
        prefix: "claude-opus",
        flagship_token: None,
    };
    const GPT: FrontierFamily = FrontierFamily {
        prefix: "gpt",
        flagship_token: None,
    };
    const GEMINI_NEON: FrontierFamily = FrontierFamily {
        prefix: "gemini",
        flagship_token: Some("neon"),
    };
    const GEMINI: FrontierFamily = FrontierFamily {
        prefix: "gemini",
        flagship_token: Some("pro"),
    };
    const GROK: FrontierFamily = FrontierFamily {
        prefix: "grok",
        flagship_token: None,
    };
    const COMPOSER: FrontierFamily = FrontierFamily {
        prefix: "composer",
        flagship_token: None,
    };
    match activation.provider_id.as_deref() {
        Some("claude") | Some("claude-api") => &[CLAUDE, FABLE],
        Some("openai") | Some("openai-api") | Some("azure-openai") => &[GPT],
        // Cursor's own Composer is preferred when present. Its proxy routes
        // use the same ordering as Copilot and OpenRouter otherwise.
        Some("cursor") => &[COMPOSER, CLAUDE, FABLE, GPT],
        Some("copilot") | Some("openrouter") => &[CLAUDE, FABLE, GPT],
        Some("grok-build" | "xai") => &[GROK],
        // Bedrock hosts Claude under `anthropic.claude-opus-...` (prefix stripped
        // by normalize), so the Claude family applies.
        Some("bedrock") => &[CLAUDE],
        Some("gemini" | "gemini-api") => &[GEMINI],
        Some("antigravity") => &[GEMINI_NEON, GEMINI],
        _ => &[],
    }
}

/// Parse a model version within one known frontier family. Curated defaults may
/// carry a quality-profile suffix such as `gpt-5.6-sol`; when `allow_suffix` is
/// true, the leading numeric release is still used as the promotion baseline.
/// Live GPT candidates may carry a named general profile; other families stay
/// numeric-only. Cheap/specialized variants never self-promote merely because
/// they contain a higher version number.
fn parse_frontier_version_for_family(
    normalized_model: &str,
    family: FrontierFamily,
    allow_suffix: bool,
) -> Option<Vec<u64>> {
    if family.prefix == "gpt" && !allow_suffix {
        return model_routing_policy::parse_gpt_frontier_version(normalized_model);
    }
    if !normalized_model.starts_with(family.prefix) {
        return None;
    }

    match family.flagship_token {
        None => {
            // A numeric remainder rules out every tier suffix for bare
            // families without scanning a list of known specializations.
            let remainder = normalized_model[family.prefix.len()..].strip_prefix(['-', '.'])?;
            if !allow_suffix {
                return parse_version_components(remainder);
            }
            let mut version = Vec::new();
            for part in remainder.split(['.', '-']) {
                if part.is_empty() {
                    continue;
                }
                match part.parse::<u64>() {
                    Ok(number) => version.push(number),
                    Err(_) if !version.is_empty() => break,
                    Err(_) => return None,
                }
            }
            (!version.is_empty()).then_some(version)
        }
        Some(flagship_token) => {
            // Flagship-token family (Gemini): the id must contain the flagship
            // token and nothing else but version numbers + that token. Reject any
            // other word (e.g. `flash`, `lite`).
            let remainder = normalized_model[family.prefix.len()..].trim_matches(['-', '.', ' ']);
            if remainder.is_empty() {
                return None;
            }
            let mut version = Vec::new();
            let mut saw_flagship_token = false;
            for part in remainder.split(['.', '-']) {
                if part.is_empty() {
                    continue;
                }
                if part == flagship_token {
                    saw_flagship_token = true;
                    continue;
                }
                if saw_flagship_token && matches!(part, "low" | "medium" | "high" | "xhigh") {
                    continue;
                }
                let number: u64 = part.parse().ok()?; // any other word => reject
                version.push(number);
            }
            if !saw_flagship_token || version.is_empty() {
                return None;
            }
            Some(version)
        }
    }
}

/// Parse a dash/dot-separated numeric version remainder (`4-8`, `5.5`) into a
/// component vector. Returns `None` if any component is non-numeric or empty.
fn parse_version_components(remainder: &str) -> Option<Vec<u64>> {
    if remainder.is_empty() {
        return None;
    }
    let mut version = Vec::new();
    for part in remainder.split(['.', '-']) {
        if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        version.push(part.parse::<u64>().ok()?);
    }
    (!version.is_empty()).then_some(version)
}

/// Compare two version vectors component-wise (semver-like). Missing trailing
/// components are treated as 0 so `[5]` < `[5, 1]`.
fn version_cmp(a: &[u64], b: &[u64]) -> std::cmp::Ordering {
    let len = a.len().max(b.len());
    for i in 0..len {
        let av = a.get(i).copied().unwrap_or(0);
        let bv = b.get(i).copied().unwrap_or(0);
        match av.cmp(&bv) {
            std::cmp::Ordering::Equal => continue,
            other => return other,
        }
    }
    std::cmp::Ordering::Equal
}

/// Whether `current` already matches or outranks `candidate` as a frontier
/// release. Both ids are normalized, then parsed as flagship versions within
/// the Claude family (the only family Bedrock hosts). Ids without a parseable
/// frontier version compare as "not better", so callers keep the current
/// default instead of swapping in an unknown id.
///
/// Used by the Bedrock placeholder promotion: the shipped default is a real
/// flagship (Opus 5.5), so a cached catalog must never demote it to an older
/// available model.
pub(crate) fn frontier_version_le(current: &str, candidate: &str) -> bool {
    let current_version = frontier_version_for_bedrock(current);
    let candidate_version = frontier_version_for_bedrock(candidate);
    match (current_version, candidate_version) {
        (Some(current), Some(candidate)) => {
            version_cmp(&current, &candidate) != std::cmp::Ordering::Less
        }
        // No comparable frontier versions: treat the candidate as not an
        // upgrade so the default stays put.
        _ => true,
    }
}

fn frontier_version_for_bedrock(model: &str) -> Option<Vec<u64>> {
    const CLAUDE: FrontierFamily = FrontierFamily {
        prefix: "claude-opus",
        flagship_token: None,
    };
    let normalized = normalize_model_for_preference(model);
    parse_frontier_version_for_family(&normalized, CLAUDE, false)
}

/// Rank eligible releases within the strongest available flagship family.
/// A catalog entry can be both bundled and newer than the preferred entry:
/// comparing against the maximum *bundled* version would suppress exactly
/// that upgrade. Use curated order for family preferences and version ties.
fn newest_frontier_release(
    activation: &AuthActivationResult,
    routes: &[&ModelRoute],
) -> Option<String> {
    let orders = provider_preferred_model_orders(activation);
    let families = frontier_families(activation);
    if families.is_empty() {
        return None;
    }
    let candidates: Vec<_> = routes
        .iter()
        .map(|route| {
            let id = normalize_model_for_preference(&route.model);
            let rank = normalized_model_rank(orders, &id);
            (*route, id, rank)
        })
        .collect();
    let curated = candidates
        .iter()
        .filter(|(_, _, rank)| *rank != usize::MAX)
        .min_by_key(|(_, _, rank)| *rank);

    for &family in families {
        let Some((winner, version, _)) = candidates
            .iter()
            .filter_map(|(route, id, rank)| {
                let version = parse_frontier_version_for_family(id, family, false)?;
                // Prefer the curated profile at the same release (e.g. Sol over
                // a bare GPT id), then low effort for newly discovered Neon IDs.
                let effort = match id.rsplit('-').next() {
                    Some("low") => 0,
                    Some("medium") => 1,
                    Some("high") => 2,
                    Some("xhigh") => 3,
                    _ => 4,
                };
                Some((route, version, (*rank, effort)))
            })
            .min_by(|(_, a, ar), (_, b, br)| version_cmp(b, a).then(ar.cmp(br)))
        else {
            continue;
        };
        if let Some((_, id, _)) = curated
            && parse_frontier_version_for_family(id, family, false).is_none()
            // An older general GPT still beats a newer bundled Pro, Codex
            // or web-only variant. Those are not competing flagship families.
            && !(family.prefix == "gpt" && id.starts_with("gpt-"))
        {
            // Compare across families at the winner's place in the curated
            // order, never against the newest *bundled* release. For example,
            // Opus 4.x belongs below Fable 5, but Opus 5.x belongs above it.
            let preferred_family = orders
                .iter()
                .flat_map(|order| order.iter())
                .map(|model| normalize_model_for_preference(model))
                .take_while(|known| known != id)
                .any(|known| {
                    parse_frontier_version_for_family(&known, family, true)
                        .is_some_and(|v| !version_cmp(&version, &v).is_lt())
                });
            if !preferred_family {
                continue;
            }
        }
        return Some(winner.model.clone());
    }
    None
}

fn route_matches_activation(route: &ModelRoute, activation: &AuthActivationResult) -> bool {
    let api_method = route.api_method_kind();
    let Some(provider_id) = activation.provider_id.as_deref() else {
        if let Some(label) = activation.provider_label.as_deref()
            && route.provider.eq_ignore_ascii_case(label)
        {
            return true;
        }
        return false;
    };

    if api_method.matches_openai_compatible_profile(provider_id) {
        return true;
    }

    if route.api_method.eq_ignore_ascii_case(provider_id) {
        return true;
    }

    match provider_id {
        "claude" => {
            return matches!(
                api_method,
                crate::provider::ModelRouteApiMethod::ClaudeOAuth
            );
        }
        "claude-api" => {
            return route.provider.eq_ignore_ascii_case("Anthropic")
                && matches!(
                    api_method,
                    crate::provider::ModelRouteApiMethod::AnthropicApiKey
                );
        }
        "openai" => {
            return matches!(
                api_method,
                crate::provider::ModelRouteApiMethod::OpenAIOAuth
            );
        }
        "openai-api" => {
            return matches!(
                api_method,
                crate::provider::ModelRouteApiMethod::OpenAIApiKey
            );
        }
        "gemini" => {
            // Gemini's Code Assist OAuth routes carry the `code-assist-oauth`
            // api_method (not the bare provider id), so match on the parsed kind
            // like the other native credential routes above.
            return matches!(
                api_method,
                crate::provider::ModelRouteApiMethod::CodeAssistOAuth
            );
        }
        "antigravity" => {
            // Antigravity routes carry the `https` api_method and display
            // provider `"Antigravity"`, while the login descriptor label is
            // `"Google (Antigravity)"`, so match explicitly like the other
            // native credential routes above.
            return matches!(
                api_method,
                crate::provider::ModelRouteApiMethod::Antigravity
            ) || route.provider.eq_ignore_ascii_case("Antigravity");
        }
        "jcode" => {
            // Jcode subscription routes deliberately keep their managed public
            // identity even though the runtime reuses OpenRouter transport code.
            return matches!(
                api_method,
                crate::provider::ModelRouteApiMethod::JcodeSubscription
            );
        }
        "grok-build" => {
            return matches!(api_method, crate::provider::ModelRouteApiMethod::GrokBuild);
        }
        "azure-openai" => {
            // Azure OpenAI reuses the OpenRouter transport (configured via Azure
            // env), so its routes carry the `openrouter` api_method while keeping
            // the `azure-openai` runtime identity.
            return matches!(api_method, crate::provider::ModelRouteApiMethod::OpenRouter);
        }
        _ => {}
    }

    // OpenAI-compatible auth has a concrete catalog namespace. Accepting a
    // matching display label or generic `openai-compatible` route as success can
    // hide stale/mixed catalogs, especially when providers share model IDs.
    // Legacy/local TUI auth notifications only carry the provider label, so
    // derive this constraint from the normalized profile id as well as explicit
    // protocol metadata.
    if crate::provider_catalog::openai_compatible_profile_by_id(provider_id).is_some()
        || activation.expected_runtime.as_deref() == Some("openai-compatible")
        || activation.expected_catalog_namespace.is_some()
    {
        return false;
    }

    if let Some(label) = activation.provider_label.as_deref()
        && route.provider.eq_ignore_ascii_case(label)
    {
        return true;
    }

    false
}

pub fn normalized_auth_provider_id(provider_hint: Option<&str>) -> Option<&'static str> {
    let provider = provider_hint?.trim();
    if provider.eq_ignore_ascii_case("azure")
        || provider.eq_ignore_ascii_case("azure-openai")
        || provider.eq_ignore_ascii_case("azure openai")
    {
        Some("azure-openai")
    } else if let Some(profile) =
        crate::provider_catalog::resolve_openai_compatible_profile_selection(provider)
    {
        Some(profile.id)
    } else if let Some(descriptor) = crate::provider_catalog::resolve_login_provider(provider) {
        normalized_login_provider_id(descriptor.id)
    } else {
        None
    }
}

/// Pick the preferred first-run provider when the machine already has working
/// OpenAI and/or Anthropic credentials. Keep this aligned with
/// `jcode_provider_core::auto_default_provider`: Claude wins when both families
/// are available, and OAuth wins over an API key within the same family.
///
/// Returning the auth-specific provider id (`openai` vs `openai-api`, `claude`
/// vs `claude-api`) matters because post-login activation uses it to select the
/// matching route and its strongest available model.
pub fn preferred_frontier_auth_provider(status: &crate::auth::AuthStatus) -> Option<&'static str> {
    use crate::auth::AuthState;

    if status.anthropic.state == AuthState::Available {
        if status.anthropic.has_oauth && status.anthropic.oauth_state == AuthState::Available {
            return Some("claude");
        }
        if status.anthropic.has_api_key {
            return Some("claude-api");
        }
        return Some("claude");
    }

    if status.openai == AuthState::Available {
        if status.openai_has_oauth && status.openai_oauth_state == AuthState::Available {
            return Some("openai");
        }
        if status.openai_has_api_key {
            return Some("openai-api");
        }
        // Preserve compatibility with older/partial status snapshots that only
        // populated the aggregate state.
        return Some("openai");
    }

    None
}

fn normalized_login_provider_id(provider_id: &str) -> Option<&'static str> {
    match provider_id.trim().to_ascii_lowercase().as_str() {
        "claude" | "anthropic" => Some("claude"),
        "anthropic-api" | "claude-api" | "anthropic-key" | "claude-key" => Some("claude-api"),
        "openai" => Some("openai"),
        "openai-api" | "openai-key" | "openai-apikey" | "openai-platform" | "platform-openai" => {
            Some("openai-api")
        }
        "openrouter" => Some("openrouter"),
        "jcode" | "subscription" | "jcode-subscription" => Some("jcode"),
        "grok-build" => Some("grok-build"),
        "bedrock" | "aws-bedrock" | "aws_bedrock" => Some("bedrock"),
        "cursor" => Some("cursor"),
        "copilot" => Some("copilot"),
        "gemini" => Some("gemini"),
        "antigravity" => Some("antigravity"),
        _ => None,
    }
}

pub fn provider_display_label(provider_id: Option<&str>) -> Option<String> {
    let provider = normalized_auth_provider_id(provider_id)?;
    if provider == "azure-openai" {
        return Some("Azure OpenAI".to_string());
    }
    crate::provider_catalog::openai_compatible_profile_by_id(provider)
        .map(|profile| profile.display_name.to_string())
        .or_else(|| {
            crate::provider_catalog::resolve_login_provider(provider)
                .map(|descriptor| descriptor.display_name.to_string())
        })
        .or_else(|| Some(provider.to_string()))
}

#[path = "lifecycle_activation.rs"]
mod activation;
pub use activation::*;
pub fn model_switch_request_for_provider_id(
    provider_id: Option<&str>,
    provider_name: &str,
    model: &str,
) -> String {
    match normalized_auth_provider_id(provider_id) {
        Some("azure-openai") => format!("openrouter:{}", model),
        Some(profile_id)
            if profile_id != "azure-openai"
                && crate::provider_catalog::openai_compatible_profile_by_id(profile_id)
                    .is_some() =>
        {
            format!("{}:{}", profile_id, model)
        }
        Some("claude") => format!("claude-oauth:{}", model),
        Some("claude-api") => format!("claude-api:{}", model),
        Some("openai") => format!("openai-oauth:{}", model),
        Some("openai-api") => format!("openai-api:{}", model),
        Some("openrouter") => format!("openrouter:{}", model),
        // A relay also offers the same model on native credentials. Do not
        // turn a subscription login into a bare switch on the current one.
        Some("jcode") if provider_name == "serverless" => format!("jcode:{model}"),
        Some("jcode") => model.to_string(),
        Some("grok-build") => crate::provider::grok_build_model_spec(model),
        Some("bedrock") => format!("bedrock:{}", model),
        Some("cursor") => format!("cursor:{}", model),
        Some("copilot") => format!("copilot:{}", model),
        Some("gemini") => format!("gemini:{}", model),
        Some("antigravity") => format!("antigravity:{}", model),
        _ => model.to_string(),
    }
}

#[cfg(test)]
#[path = "lifecycle_tests/mod.rs"]
mod tests;

#[cfg(test)]
mod real_catalog_tests {
    /// Snapshot of the real OpenRouter `/models` catalog (466 ids, Oct 2026).
    /// Includes the hazards a synthetic list misses: `:batch` variants,
    /// `~anthropic/claude-opus-latest` aliases, and newer non-Claude releases
    /// (`mistralai/mistral-large-4-0`) that recency alone would pick.
    const OPENROUTER_IDS: &str = include_str!("openrouter_catalog_snapshot.json");

    #[test]
    fn real_openrouter_catalog_ranks_to_claude_opus_flagship() {
        let ids: Vec<String> = serde_json::from_str(OPENROUTER_IDS).expect("snapshot");
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        assert_eq!(
            super::ranked_flagship_for_provider("openrouter", &refs).as_deref(),
            Some("anthropic/claude-opus-5.5")
        );
    }
}
