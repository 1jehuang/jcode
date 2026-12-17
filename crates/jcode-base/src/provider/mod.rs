mod accessors;
mod account_failover;
mod account_selection;
pub mod activation;
pub mod anthropic;
pub mod antigravity;
pub mod bedrock;
mod catalog_memo;
mod catalog_refresh;
mod catalog_routes;
pub use catalog_memo::bump_catalog_generation;
use catalog_memo::{RoutesMemoEntry, catalog_generation, next_catalog_scope};
pub mod catalog_scheduler;
pub mod copilot;
pub mod cursor;
mod cursor_acp_selection;
mod dispatch;
pub mod external;
mod failover;
mod fingerprint;
pub mod gemini;
mod image_clamp;
// Test-only facade re-export: `provider/tests.rs` drives the modality
// recovery paths through `super::image_capability`, the same facade the
// production failover path uses.
#[cfg(test)]
pub use jcode_provider_core::image_capability;
pub mod jcode;
pub mod models;
mod multi_provider;
pub mod openai;
pub mod openai_request;
pub mod openrouter;
pub mod pricing;
mod registry;
mod route_builders;
mod routing;
mod selection;
mod session_context;
mod startup;
mod state;
mod stream_start;
mod stream_timeout;

use crate::auth;
use crate::message::{Message, ToolDefinition};
use account_failover::{
    account_usage_probe, active_account_label_for_provider, maybe_annotate_limit_summary,
    same_provider_account_failover_enabled,
};
use anyhow::{Context, Result, anyhow};
use async_trait::async_trait;
#[cfg(test)]
use jcode_provider_core::FailoverDecision;
use registry::ProviderRegistry;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use std::time::Instant;

pub use account_failover::{has_alternate_account_in_pool, has_eligible_alternate_account};
pub use catalog_routes::{
    append_simplified_anthropic_model_routes, configured_reasoning_efforts,
    remote_current_openai_compatible_route_for_model, remote_model_is_server_copilot_only,
    remote_model_routes_fallback, remote_model_routes_lightweight_fallback,
    remote_model_should_offer_copilot_route, remote_openai_compatible_route_for_model,
    simplified_model_routes_for_picker, simplified_model_routes_for_provider,
};
pub use jcode_provider_core::attempt_tracker;
pub use jcode_provider_core::cli_provider_arg_for_session_key;
pub use jcode_provider_core::{
    ALL_CLAUDE_MODELS, ALL_OPENAI_MODELS, CHATGPT_WEB_MODEL, CHEAPNESS_REFERENCE_INPUT_TOKENS,
    CHEAPNESS_REFERENCE_OUTPUT_TOKENS, CredentialMode, DEFAULT_CONTEXT_LIMIT, EventStream,
    JCODE_USER_AGENT, ModelCapabilities, ModelCatalogRefreshSummary, ModelRoute,
    ModelRouteApiMethod, NativeCompactionResult, NativeToolResult, NativeToolResultSender,
    PremiumMode, Provider, RouteBillingKind, RouteCheapnessEstimate, RouteCostConfidence,
    RouteCostSource, RouteSelection, RuntimeKey, dedupe_model_routes,
    explicit_model_provider_prefix, fresh_transport_client, grok_build_model_spec,
    inferred_reasoning_efforts, model_name_for_provider, normalize_copilot_model_name,
    oauth_account_label, provider_from_model_key, reasoning::default_reasoning_effort,
    shared_http_client, summarize_model_catalog_refresh,
};
pub use jcode_provider_core::{
    FallbackPickOptions, error_looks_like_credential_failure, model_route_provider_labels_match,
    normalize_model_route_provider_label, pick_next_fallback_route,
    pick_next_fallback_route_with_options,
};
pub use jcode_provider_core::{ProviderFailoverPrompt, parse_failover_prompt_message};
pub use route_builders::{
    active_named_profile_ids, build_anthropic_oauth_route, build_chatgpt_web_route,
    build_copilot_route, build_openai_api_key_route, build_openai_oauth_route,
    build_openrouter_auto_route, build_openrouter_endpoint_route,
    build_openrouter_fallback_provider_route, is_listable_model_name,
    listable_model_names_from_routes, named_profile_model_label, named_profile_model_labels,
    openrouter_catalog_model_id,
};
pub(crate) use routing::{
    anthropic_api_key_route_availability, anthropic_oauth_route_availability,
};

/// Process-wide handle to the live agent provider, registered by `Server::new`
/// so the memory sidecar can dispatch small model calls via
/// [`Provider::complete_simple`] on providers without a sidecar HTTP client.
static ACTIVE_PROVIDER: RwLock<Option<Arc<dyn Provider>>> = RwLock::new(None);

/// Pick the newest usable Bedrock flagship from `routes`, if it should replace
/// the placeholder default. Pure so it can be tested without AWS.
///
/// Only the placeholder is ever replaced, and only by a strictly newer
/// frontier release; older or unparseable candidates keep the current model.
fn bedrock_promoted_default(current: &str, routes: &[ModelRoute]) -> Option<String> {
    if current != bedrock::BedrockProvider::PLACEHOLDER_DEFAULT_MODEL {
        return None;
    }
    let usable: Vec<&str> = routes
        .iter()
        .filter(|route| route.available)
        .map(|route| route.model.as_str())
        .collect();
    let best = crate::auth::lifecycle::preferred_model_for_provider("bedrock", &usable)
        .filter(|best| best != current)?;
    if crate::auth::lifecycle::frontier_version_le(current, &best) {
        return None;
    }
    Some(best)
}

fn promote_bedrock_placeholder_default(bedrock: &bedrock::BedrockProvider) {
    // The hardcoded known list has unverified availability, so only promote
    // from a real catalog.
    if !bedrock.has_catalog() {
        return;
    }
    if let Some(best) = bedrock_promoted_default(&bedrock.model(), &bedrock.model_routes()) {
        bedrock.replace_placeholder_default_model(&best);
    }
}

/// Build a Bedrock provider whose default is already the newest flagship in its
/// cached catalog, instead of the stale placeholder.
pub(crate) fn new_bedrock_provider() -> bedrock::BedrockProvider {
    let provider = bedrock::BedrockProvider::new();
    promote_bedrock_placeholder_default(&provider);
    provider
}

/// Whether any message in the request carries an image block. Cheap pre-scan
/// for the modality-rejection retry path so non-image requests never pay for
/// the capability bookkeeping.
fn messages_contain_images(messages: &[Message]) -> bool {
    messages
        .iter()
        .flat_map(|message| message.content.iter())
        .any(|block| matches!(block, crate::message::ContentBlock::Image { .. }))
}

/// Register the live agent provider so background helpers (memory sidecar) can
/// reach whatever provider the user is actually running on. Safe to call more
/// than once; the most recent registration wins.
pub fn set_active_provider(provider: Arc<dyn Provider>) {
    *ACTIVE_PROVIDER
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(provider);
}

/// Deep-fork a runtime whose `Provider::fork` already isolates model state
/// (Gemini, Copilot API). Both keep their model in an internal
/// `Arc<RwLock<String>>`; their `fork` implementations construct a fresh
/// lock seeded from the current model, so `set_model` on the fork cannot leak
/// back into the main agent's selection. Sidecar completions rely on this:
/// `complete_via_provider` calls `set_model(memory_model)` on a forked handle,
/// and the main conversation model must stay untouched.
fn fork_shared_model_runtime(runtime: Arc<dyn Provider>) -> Arc<dyn Provider> {
    runtime.fork()
}

/// Fetch the registered active provider, if any. Returns a forked handle so the
/// caller gets an independent provider instance (per the [`Provider::fork`]
/// contract) that will not interfere with the main agent's model selection.
pub fn active_provider_fork() -> Option<Arc<dyn Provider>> {
    ACTIVE_PROVIDER
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .map(|p| p.fork())
}

/// Provider-agnostic streaming idle-timeout budgets; see [`stream_timeout`]
/// for the base budget and reasoning-effort scaling (issue #434).
pub use stream_timeout::{
    MAX_STREAM_IDLE_TIMEOUT_MULTIPLIER, max_stream_idle_timeout, stream_idle_timeout,
    stream_idle_timeout_for_effort, stream_idle_timeout_multiplier_for_effort,
};

/// Effective `[provider] request_compression` policy; unknown values fall back
/// to the shipped `Auto` default.
pub fn request_compression_mode() -> jcode_provider_core::request_compression::CompressionMode {
    use jcode_provider_core::request_compression::CompressionMode;
    CompressionMode::parse(&crate::config::config().provider.request_compression)
        .unwrap_or(CompressionMode::Auto)
}

/// Whether reasoning deltas are persisted in session history for later provider
/// context reconstruction. Display is controlled separately by
/// `display.show_thinking`; Anthropic is included only because we preserve its
/// thinking signatures in `ContentBlock::AnthropicThinking`.
pub fn stores_reasoning_content_for_context(provider_name: &str) -> bool {
    if !crate::config::config().provider.preserve_reasoning_context {
        return false;
    }
    matches!(
        provider_name.to_ascii_lowercase().as_str(),
        "openrouter" | "anthropic" | "claude" | "openai"
    )
}

#[path = "direct_profile_routes.rs"]
mod direct_profile_routes;
#[cfg(test)]
pub(crate) use direct_profile_routes::OPENAI_COMPATIBLE_PROFILE_CATALOG_SOFT_REFRESH_SECS;
pub(crate) use direct_profile_routes::cached_live_models_for_openai_compatible_profile;
#[cfg(test)]
use direct_profile_routes::openai_compatible_profile_catalog_cache_is_stale;
use direct_profile_routes::{
    configured_standard_openrouter_profile_routes, direct_openai_compatible_profile_routes,
    standard_openrouter_profile_configured,
};
/// Strip an explicit Jcode subscription prefix (`jcode:` or
/// `jcode-subscription:`) from a model spec.
pub(crate) fn jcode_subscription_model_prefix(model: &str) -> Option<&str> {
    let (prefix, rest) = model.split_once(':')?;
    let prefix = prefix.trim();
    if !(prefix.eq_ignore_ascii_case("jcode") || prefix.eq_ignore_ascii_case("jcode-subscription"))
    {
        return None;
    }
    let rest = rest.trim();
    (!rest.is_empty()).then_some(rest)
}

use self::dispatch::CompletionMode;

mod session_restore;
pub use self::models::begin_forced_anthropic_model_catalog_refresh_for_scope;
pub use self::models::{
    AccountModelAvailability, AccountModelAvailabilityState, AnthropicModelCatalog,
    ModelCatalogHttpStatus, OpenAIModelCatalog, anthropic_catalog_scope_for_route,
    begin_anthropic_model_catalog_refresh, begin_anthropic_model_catalog_refresh_for_scope,
    begin_openai_model_catalog_refresh, cached_anthropic_model_ids,
    cached_anthropic_model_ids_for_scope, cached_context_limit_for_model, cached_openai_model_ids,
    cached_openai_reasoning_efforts, clear_all_model_unavailability_for_account,
    clear_all_provider_unavailability_for_account,
    clear_claude_provider_unavailability_for_account_label, clear_model_unavailable_for_account,
    clear_openai_provider_unavailability_for_account_label, clear_provider_unavailable_for_account,
    context_limit_for_model, context_limit_for_model_with_provider, fetch_anthropic_model_catalog,
    fetch_anthropic_model_catalog_oauth, fetch_anthropic_model_catalog_with_headers,
    fetch_openai_api_key_model_catalog, fetch_openai_context_limits, fetch_openai_model_catalog,
    finish_anthropic_model_catalog_refresh_for_scope, finish_openai_model_catalog_refresh,
    format_account_model_availability_detail, get_best_available_openai_model,
    is_model_available_for_account, is_transient_model_access_message, known_anthropic_model_ids,
    known_anthropic_model_ids_for_scope, known_openai_model_ids, model_availability_for_account,
    model_unavailability_detail_for_account, note_openai_model_catalog_refresh_attempt,
    openai_platform_api_key_configured, persist_anthropic_model_catalog,
    persist_anthropic_model_catalog_for_scope, persist_openai_model_catalog,
    populate_account_models, populate_anthropic_models, populate_anthropic_models_for_scope,
    populate_context_limits, populate_context_limits_from_config,
    populate_context_limits_from_config_value, provider_for_model, provider_for_model_with_hint,
    provider_unavailability_detail_for_account, provider_unavailability_detail_for_account_label,
    record_model_unavailable_for_account, record_provider_unavailable_for_account,
    record_provider_unavailable_for_account_label, refresh_openai_model_catalog_in_background,
    resolve_model_capabilities, should_refresh_anthropic_model_catalog,
    should_refresh_anthropic_model_catalog_for_scope, should_refresh_openai_model_catalog,
};
pub use self::models::{
    begin_openai_model_catalog_refresh_for_scope, cached_openai_model_ids_for_scope,
    cached_openai_reasoning_efforts_for_scope, cached_openai_service_tiers_for_scope,
    clear_model_unavailable_for_scope, finish_openai_model_catalog_refresh_for_scope,
    get_best_available_openai_model_for_scope, known_openai_model_ids_for_scope,
    model_availability_for_scope, openai_catalog_scope_for_credential,
    persist_openai_model_catalog_for_scope, populate_account_models_for_scope,
    record_model_unavailable_for_scope, refresh_openai_model_catalog_in_background_for_scope,
    should_refresh_openai_model_catalog_for_scope,
};
pub use self::selection::DefaultModelSelection;
use self::selection::{ActiveProvider, ProviderAvailability};
use self::state::ProviderState;
pub use self::state::{ProviderModelSelectionSource, ProviderRuntimeState, ProviderStateEvent};
pub use session_restore::*;

pub(crate) const GROK_BUILD_PROFILE_ID: &str = "grok-build";

/// MultiProvider wraps multiple providers and allows seamless model switching
pub struct MultiProvider {
    /// Direct Anthropic API provider (no Python dependency)
    anthropic: RwLock<Option<Arc<dyn Provider>>>,
    openai: RwLock<Option<Arc<dyn Provider>>>,
    /// GitHub Copilot API provider (direct API, hot-swappable after login).
    /// Held as `dyn Provider`: the concrete runtime lives downstream in
    /// `jcode-provider-copilot-runtime` and is instantiated through
    /// `external::instantiate_external_provider`.
    copilot_api: RwLock<Option<Arc<dyn Provider>>>,
    /// Antigravity provider (direct HTTPS, hot-swappable after login). Held as
    /// `dyn Provider`: the concrete runtime lives downstream in
    /// `jcode-provider-antigravity-runtime` and is instantiated through
    /// `external::instantiate_external_provider`.
    antigravity: RwLock<Option<Arc<dyn Provider>>>,
    /// Gemini provider (hot-swappable after login). Held as `dyn Provider`:
    /// the concrete runtime lives downstream in `jcode-provider-gemini-runtime`
    /// and is instantiated through `external::instantiate_external_provider`.
    gemini: RwLock<Option<Arc<dyn Provider>>>,
    /// Cursor provider (native/direct API, hot-swappable after login). Held as
    /// `dyn Provider`: the concrete runtime lives downstream in
    /// `jcode-provider-cursor-runtime` and is instantiated through
    /// `external::instantiate_external_provider`.
    cursor: RwLock<Option<Arc<dyn Provider>>>,
    /// Cursor CLI ACP provider (external, hot-swappable). Held as
    /// `dyn Provider`: the concrete runtime lives downstream in
    /// `jcode-provider-cursor-acp-runtime` and is instantiated through
    /// `external::instantiate_external_provider`.
    cursor_acp: RwLock<Option<Arc<dyn Provider>>>,
    /// AWS Bedrock provider (native Converse/ConverseStream, IAM/SigV4)
    bedrock: RwLock<Option<Arc<bedrock::BedrockProvider>>>,
    /// OpenRouter API provider
    openrouter: RwLock<Option<Arc<dyn Provider>>>,
    /// Direct OpenAI-compatible runtimes keyed by profile id.
    ///
    /// These use the same wire protocol implementation as OpenRouter, but must
    /// not occupy the real OpenRouter slot. Keeping them separate prevents a
    /// compatible endpoint selection from corrupting later OpenRouter model
    /// switches, catalog display, or auth refresh handling.
    openai_compatible_profiles: RwLock<HashMap<String, Arc<dyn Provider>>>,
    active_openai_compatible_profile: RwLock<Option<String>>,
    /// Stable application session identity, retained across runtime replacement.
    session_id: RwLock<Option<String>>,
    working_dir: RwLock<Option<std::path::PathBuf>>,
    active: RwLock<ActiveProvider>,
    /// Active external runtime not represented in the `ActiveProvider` enum
    /// (currently only `"cursor-acp"`). When set, completions bypass the
    /// normal `ActiveProvider`-based failover loop and dispatch directly to
    /// the corresponding sub-provider. Cleared by `set_active_provider`.
    active_external: RwLock<Option<String>>,
    /// Use Claude CLI instead of direct API (legacy mode)
    /// Notifications generated during provider/account auto-selection.
    /// The TUI should drain and display these on session start.
    startup_notices: RwLock<Vec<String>>,
    /// CLI/environment selection to use when creating fresh sessions. This is
    /// only an initial preference and never restricts later model switches.
    initial_provider: Option<ActiveProvider>,
    /// Short-TTL memo for the full route-catalog build.
    ///
    /// Building the catalog is expensive (per-route pricing lookups, endpoint
    /// cache reads, credential probes) and the shared server rebuilds it for
    /// every connection whenever a `ModelsUpdated` bus event fans out. During
    /// a burst of client spawns that multiplied into hundreds of builds within
    /// a couple of seconds, saturating every core. The memo collapses those
    /// into one build per TTL window; auth/model changes invalidate it
    /// explicitly so pickers never see stale routes after a switch.
    /// Unique configuration lineage, preserved only by equivalent forks.
    catalog_scope: u64,
    routes_memo: Mutex<Option<Arc<RoutesMemoEntry>>>,
    /// Number of model-catalog prefetches launched by the latest auth refresh.
    /// Shared by forks so the server can wait for real work rather than sleeping
    /// through a fixed quiet period after login.
    post_auth_refreshes_pending: Arc<std::sync::atomic::AtomicUsize>,
}

impl MultiProvider {
    #[cfg(test)]
    fn same_provider_account_candidates(provider: ActiveProvider) -> Vec<String> {
        account_failover::same_provider_account_candidates(provider)
    }

    async fn try_auto_banked_reset(
        &self,
        provider: ActiveProvider,
        reason: &str,
        messages: &[Message],
        tools: &[ToolDefinition],
        mode: CompletionMode<'_>,
    ) -> Result<bool> {
        if !self.provider_uses_oauth_accounts(provider) {
            return Ok(false);
        }
        let config = crate::config::Config::load().provider;
        let enabled = match provider {
            ActiveProvider::OpenAI => config.openai_auto_banked_reset,
            ActiveProvider::Claude => config.anthropic_auto_fable_reset,
            _ => false,
        };
        if !enabled {
            return Ok(false);
        }
        if let Some(prompt) = self.auto_reset_route_prompt(provider, reason, messages, tools, mode)
        {
            // Preserve the router's exact-route approval/countdown boundary.
            // A reset must not spend a grant while a permitted route is ready.
            let account = self
                .selected_account_for_provider(provider)
                .or_else(|| active_account_label_for_provider(provider));
            models::record_provider_unavailable_for_account_label(
                Self::provider_key(provider),
                account.as_deref(),
                reason,
            );
            return Err(anyhow::anyhow!(prompt.to_error_message()));
        }
        let account = self
            .selected_account_for_provider(provider)
            .or_else(|| active_account_label_for_provider(provider));
        let reset = match provider {
            ActiveProvider::OpenAI => crate::usage::auto_reset_weekly_usage(account).await,
            ActiveProvider::Claude => crate::usage::auto_reset_fable_usage(account).await,
            _ => return Ok(false),
        };
        Ok(match reset {
            Ok(true) => {
                self.startup_notices
                    .write()
                    .unwrap_or_else(|p| p.into_inner())
                    .push(format!(
                        "{} usage is available again after earned-reset recovery. Continuing automatically.",
                        Self::provider_label(provider)
                    ));
                true
            }
            Ok(false) => false,
            Err(error) => {
                crate::logging::warn(&format!("Automatic banked reset failed: {error:#}"));
                false
            }
        })
    }

    /// Use the same capacity, cooldown, pool and context filters as normal failover.
    fn auto_reset_route_prompt(
        &self,
        provider: ActiveProvider,
        reason: &str,
        messages: &[Message],
        tools: &[ToolDefinition],
        mode: CompletionMode<'_>,
    ) -> Option<ProviderFailoverPrompt> {
        let config = crate::config::Config::load().provider;
        if config.auto_reset_before_priority.is_none() && !config.auto_reset_only_when_no_routes {
            return None;
        }
        let (chars, tokens) = Self::estimate_request_input(messages, tools, mode);
        self.pool_prompt_before_priority(
            provider,
            reason.to_owned(),
            chars,
            tokens,
            config.auto_reset_before_priority,
        )
    }

    /// Retry only before the stream is accepted, never replay partial output.
    async fn complete_with_auto_reset(
        &self,
        provider: ActiveProvider,
        messages: &[Message],
        tools: &[ToolDefinition],
        mode: CompletionMode<'_>,
        resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        let mut may_reset = true;
        loop {
            let attempt = match mode {
                CompletionMode::Unified { system } => {
                    self.complete_on_provider(provider, messages, tools, system, resume_session_id)
                        .await
                }
                CompletionMode::Split {
                    system_static,
                    system_dynamic,
                } => {
                    self.complete_split_on_provider(
                        provider,
                        messages,
                        tools,
                        system_static,
                        system_dynamic,
                        resume_session_id,
                    )
                    .await
                }
            };
            let attempt = self.await_account_stream_start(provider, attempt).await;
            if let Err(err) = &attempt
                && messages_contain_images(messages)
                && jcode_provider_core::image_capability::error_indicates_image_rejection(
                    &err.to_string(),
                )
            {
                // Record under the same capability-scoped key the lookups
                // use (concrete runtime identity for the multiplexed
                // OpenRouter slot), so a text-only endpoint's rejection never
                // suppresses images for a vision-capable endpoint serving the
                // same model name behind the same provider slot.
                jcode_provider_core::image_capability::record_image_input_rejection(
                    Some(self.capability_key_for(provider).as_str()),
                    &self.provider_model_for(provider),
                    &err.to_string(),
                );
                crate::logging::warn(&format!(
                    "Provider {} rejected image input for this model; \
                     retrying once with images replaced by text markers",
                    Self::provider_label(provider)
                ));
                if let Some(filtered) =
                    image_clamp::filter_unsupported_outbound_images(messages, false)
                {
                    return self
                        .complete_with_auto_reset_filtered(
                            provider,
                            &filtered,
                            tools,
                            mode,
                            resume_session_id,
                        )
                        .await;
                }
                return attempt;
            }
            if may_reset
                && let Err(error) = &attempt
                && Self::classify_failover_error(error).should_mark_provider_unavailable()
                && self
                    .try_auto_banked_reset(
                        provider,
                        &Self::summarize_error(error),
                        messages,
                        tools,
                        mode,
                    )
                    .await?
            {
                may_reset = false;
                continue;
            }
            return attempt;
        }
    }

    /// Same auto-reset loop as [`Self::complete_with_auto_reset`], but for the
    /// image-filtered replay pass: the filtered snapshot already replaces
    /// image blocks, so a second modality rejection here is terminal.
    async fn complete_with_auto_reset_filtered(
        &self,
        provider: ActiveProvider,
        messages: &[Message],
        tools: &[ToolDefinition],
        mode: CompletionMode<'_>,
        resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        let mut may_reset = true;
        loop {
            let attempt = match mode {
                CompletionMode::Unified { system } => {
                    self.complete_on_provider(provider, messages, tools, system, resume_session_id)
                        .await
                }
                CompletionMode::Split {
                    system_static,
                    system_dynamic,
                } => {
                    self.complete_split_on_provider(
                        provider,
                        messages,
                        tools,
                        system_static,
                        system_dynamic,
                        resume_session_id,
                    )
                    .await
                }
            };
            let attempt = self.await_account_stream_start(provider, attempt).await;
            if may_reset
                && let Err(error) = &attempt
                && Self::classify_failover_error(error).should_mark_provider_unavailable()
                && self
                    .try_auto_banked_reset(
                        provider,
                        &Self::summarize_error(error),
                        messages,
                        tools,
                        mode,
                    )
                    .await?
            {
                may_reset = false;
                continue;
            }
            return attempt;
        }
    }

    async fn complete_with_failover(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        mode: CompletionMode<'_>,
        resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        self.bind_auto_account_for_request(self.active_provider())?;
        self.spawn_anthropic_catalog_refresh_if_needed();
        self.spawn_openai_catalog_refresh_if_needed();
        self.spawn_cursor_acp_catalog_refresh_if_needed();

        // Provider capabilities are authoritative at this request chokepoint.
        // Keep images in persisted history, but replace them in the ephemeral
        // request snapshot when the selected model/provider is text-only (#755).
        let video_messages = crate::message::video::for_provider(messages, self)?;
        let messages = video_messages.as_ref();
        let filtered_messages =
            image_clamp::filter_unsupported_outbound_images(messages, self.supports_image_input());
        let messages: &[Message] = filtered_messages.as_deref().unwrap_or(messages);

        // Downscale oversized images before the wire: >20 large screenshots
        // otherwise trip Anthropic's many-image 2000px cap (#381).
        let clamped_messages = image_clamp::clamp_outbound_images(messages);
        let messages: &[Message] = clamped_messages.as_deref().unwrap_or(messages);

        // External runtimes (cursor-acp) bypass the failover loop and dispatch
        // directly to their sub-provider.
        if let Some(ext_key) = self.active_external_provider()
            && ext_key == external::CURSOR_ACP_RUNTIME
        {
            let Some(cursor_acp) = self.cursor_acp_provider() else {
                anyhow::bail!(
                    "Cursor ACP runtime is not available. Ensure the Cursor CLI is installed and configured."
                );
            };
            return match mode {
                CompletionMode::Unified { system } => {
                    cursor_acp
                        .complete(messages, tools, system, resume_session_id)
                        .await
                }
                CompletionMode::Split {
                    system_static,
                    system_dynamic,
                } => {
                    cursor_acp
                        .complete_split(
                            messages,
                            tools,
                            system_static,
                            system_dynamic,
                            resume_session_id,
                        )
                        .await
                }
            };
        }

        // Deferred definitions only make sense for providers with native
        // deferred loading; never send them as ordinary eager tools.
        let eager_tools;
        let tools: &[ToolDefinition] =
            if !self.supports_deferred_tools() && tools.iter().any(|tool| tool.defer_loading) {
                eager_tools = ToolDefinition::eager(tools);
                &eager_tools
            } else {
                tools
            };

        let active = self.active_provider();
        // Saved account requests remain session-local. Only configured pool
        // members may propose another exact account after a startup failure.
        if let Some(bound_label) = self.selected_account_for_provider(active) {
            let key = Self::provider_key(active);
            let exists = match active {
                ActiveProvider::OpenAI => crate::auth::codex::list_accounts()?
                    .iter()
                    .any(|a| a.label == bound_label),
                ActiveProvider::Claude => crate::auth::claude::list_accounts()?
                    .iter()
                    .any(|a| a.label == bound_label),
                _ => false,
            };
            if !exists {
                anyhow::bail!(
                    "Saved account '{}' no longer exists. Select an account with /model.",
                    crate::auth::account_store::provider_account_name(key, &bound_label)
                );
            }
            if let Some(reason) =
                models::provider_unavailability_detail_for_account_label(key, Some(&bound_label))
                    .or_else(|| {
                        account_failover::multi_account_provider_kind(active)
                            .filter(|kind| {
                                crate::usage::request_account_exhausted(*kind, &bound_label)
                            })
                            .map(|_| "OAuth usage exhausted".to_string())
                    })
                && !self
                    .try_auto_banked_reset(active, &reason, messages, tools, mode)
                    .await?
            {
                self.try_same_provider_account_failover(
                    active,
                    messages,
                    tools,
                    mode,
                    &reason,
                    &mut Vec::new(),
                )
                .await?;
                anyhow::bail!(
                    "{} ({}) is unavailable: {}",
                    Self::provider_label(active),
                    crate::auth::account_store::provider_account_name(key, &bound_label),
                    reason
                );
            }
            let attempt_started = Instant::now();
            let attempt = self
                .complete_with_auto_reset(active, messages, tools, mode, resume_session_id)
                .await;
            match attempt {
                Ok(stream) => {
                    models::clear_provider_unavailability_after_request(
                        key,
                        Some(&bound_label),
                        attempt_started,
                    );
                    return Ok(stream);
                }
                Err(err) => {
                    if parse_failover_prompt_message(&err.to_string()).is_some() {
                        return Err(err);
                    }
                    let decision = Self::classify_failover_error(&err);
                    if decision.should_failover() {
                        let reason = Self::summarize_error(&err);
                        if decision.should_mark_provider_unavailable() {
                            models::record_provider_unavailable_for_account_label(
                                key,
                                Some(&bound_label),
                                &reason,
                            );
                        }
                        self.try_same_provider_account_failover(
                            active,
                            messages,
                            tools,
                            mode,
                            &reason,
                            &mut Vec::new(),
                        )
                        .await?;
                    }
                    return Err(err);
                }
            }
        }
        let sequence = Self::fallback_sequence(active);
        let mut notes: Vec<String> = Vec::new();
        let mut failover_reason: Option<String> = None;
        let (estimated_input_chars, estimated_input_tokens) =
            Self::estimate_request_input(messages, tools, mode);

        for candidate in sequence {
            let label = Self::provider_label(candidate);
            let key = self.provider_runtime_cooldown_key(candidate);

            if candidate != active {
                // Account rotation may have exhausted the pool since the first
                // error. Render guidance from current cooldowns, never from an
                // annotation captured before alternate logins were attempted.
                let reason = failover_reason
                    .clone()
                    .unwrap_or_else(|| "provider unavailable".to_string());
                let reason = if self.provider_uses_oauth_accounts(active) {
                    maybe_annotate_limit_summary(active, reason)
                } else {
                    reason
                };
                if let Some(prompt) = self.cross_provider_pool_prompt(
                    active,
                    candidate,
                    reason,
                    estimated_input_chars,
                    estimated_input_tokens,
                ) {
                    return Err(anyhow::anyhow!(prompt.to_error_message()));
                }
                continue;
            }

            if !self.provider_is_configured(candidate) {
                let note = format!("{}: not configured", label);
                if candidate == active {
                    crate::logging::warn(&format!(
                        "Failover{}: skipping active provider {} (not configured)",
                        mode.log_suffix(),
                        label
                    ));
                }
                notes.push(note);
                continue;
            }

            let cached_unavailability = provider_unavailability_detail_for_account(key);
            if let Some(reason) = cached_unavailability
                .clone()
                .or_else(|| self.provider_precheck_unavailable_reason(candidate))
                && !self
                    .try_auto_banked_reset(candidate, &reason, messages, tools, mode)
                    .await?
            {
                let note = format!("{}: {}", label, reason);
                if candidate == active {
                    crate::logging::warn(&format!(
                        "Failover{}: skipping active provider {} - {}",
                        mode.log_suffix(),
                        label,
                        reason
                    ));
                    failover_reason = Some(reason.clone());
                }
                notes.push(note);
                if cached_unavailability.is_none() {
                    record_provider_unavailable_for_account(key, &reason);
                }
                if candidate == active
                    && let Some(stream) = self
                        .try_same_provider_account_failover(
                            candidate, messages, tools, mode, &reason, &mut notes,
                        )
                        .await?
                {
                    return Ok(stream);
                }
                continue;
            }

            let attempt_started = Instant::now();
            let attempt = self
                .complete_with_auto_reset(candidate, messages, tools, mode, resume_session_id)
                .await;

            match attempt {
                Ok(stream) => {
                    models::clear_provider_unavailability_after_request(key, None, attempt_started);
                    self.record_provider_activity(candidate);
                    if candidate != active {
                        self.set_active_provider(candidate);
                        let from_label = Self::provider_label(active);
                        let to_label = Self::provider_label(candidate);
                        crate::logging::info(&format!(
                            "{}: switched from {} to {}",
                            mode.switch_log_prefix(),
                            from_label,
                            to_label
                        ));
                        self.startup_notices
                            .write()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .push(format!(
                                "⚡ Auto-fallback: {} unavailable, switched to {}",
                                from_label, to_label
                            ));
                    }
                    return Ok(stream);
                }
                Err(err) => {
                    if parse_failover_prompt_message(&err.to_string()).is_some() {
                        return Err(err);
                    }
                    let summary = Self::summarize_error(&err);
                    let display_summary = if self.provider_uses_oauth_accounts(candidate) {
                        maybe_annotate_limit_summary(candidate, summary.clone())
                    } else {
                        summary.clone()
                    };
                    let decision = Self::classify_failover_error(&err);
                    crate::logging::info(&format!(
                        "Provider {} failed{}: {} (failover={} decision={})",
                        label,
                        mode.log_suffix(),
                        display_summary,
                        decision.should_failover(),
                        decision.as_str()
                    ));
                    notes.push(format!("{}: {}", label, display_summary));
                    if decision.should_failover() {
                        if decision.should_mark_provider_unavailable() {
                            record_provider_unavailable_for_account(key, &summary);
                        }
                        if candidate == active
                            && decision.should_mark_provider_unavailable()
                            && let Some(stream) = self
                                .try_same_provider_account_failover(
                                    candidate, messages, tools, mode, &summary, &mut notes,
                                )
                                .await?
                        {
                            return Ok(stream);
                        }
                        if candidate == active {
                            failover_reason = Some(summary);
                        }
                    } else {
                        return Err(err);
                    }
                }
            }
        }

        Err(self.no_provider_available_error(&notes))
    }

    /// Record which login/credential just served a request in the
    /// cross-provider activity ledger (drives `/usage` recency sorting).
    /// Spawned off-thread: the ledger does file IO and a request was already
    /// accepted, so this must never block or fail the completion path.
    fn record_provider_activity(&self, provider: ActiveProvider) {
        let source_key = self.activity_source_key(provider);
        tokio::task::spawn_blocking(move || {
            crate::provider_activity::record_use(&source_key);
        });
    }

    /// Ledger source key for the credential `provider` will use right now.
    /// Mirrors `active_resolved_credential` for the dual-auth providers and
    /// the runtime profile resolution for the OpenRouter slot, but resolves
    /// against the *passed* provider so failover candidates attribute
    /// correctly even before `set_active_provider` runs.
    fn activity_source_key(&self, provider: ActiveProvider) -> String {
        match provider {
            ActiveProvider::Claude => {
                let uses_api_key = self
                    .anthropic_provider()
                    .map(|anthropic| match anthropic.credential_mode() {
                        anthropic::AnthropicCredentialMode::ApiKey => true,
                        anthropic::AnthropicCredentialMode::OAuth => false,
                        anthropic::AnthropicCredentialMode::Auto => {
                            crate::auth::claude::load_credentials().is_err()
                        }
                    })
                    .unwrap_or(false);
                if uses_api_key {
                    "claude:api-key".to_string()
                } else {
                    let label = crate::auth::claude::active_account_label()
                        .unwrap_or_else(|| "default".to_string());
                    format!("claude:oauth:{}", label)
                }
            }
            ActiveProvider::OpenAI => {
                let uses_api_key = self
                    .openai_provider()
                    .map(|openai| match openai.credential_mode() {
                        openai::OpenAICredentialMode::ApiKey => true,
                        openai::OpenAICredentialMode::OAuth => false,
                        openai::OpenAICredentialMode::Auto => {
                            crate::auth::codex::load_oauth_credentials().is_err()
                        }
                    })
                    .unwrap_or(false);
                if uses_api_key {
                    "openai:api-key".to_string()
                } else {
                    let label = crate::auth::codex::active_account_label()
                        .unwrap_or_else(|| "default".to_string());
                    format!("openai:oauth:{}", label)
                }
            }
            ActiveProvider::OpenRouter => {
                // The OpenRouter slot multiplexes the public aggregator, the
                // jcode subscription, and direct OpenAI-compatible profiles.
                let label = self
                    .active_openrouter_execution_provider()
                    .map(|execution| execution.runtime_display_name())
                    .unwrap_or_else(|| "OpenRouter".to_string());
                let runtime = jcode_env::var("JCODE_RUNTIME_PROVIDER").ok();
                crate::provider_activity::source_key_for_provider_label(&label, runtime.as_deref())
            }
            other => Self::provider_key(other).to_string(),
        }
    }

    fn openai_compatible_model_prefix(
        model: &str,
    ) -> Option<(crate::provider_catalog::OpenAiCompatibleProfile, &str)> {
        let (prefix, rest) = model.split_once(':')?;
        if explicit_model_provider_prefix(model).is_some() {
            return None;
        }
        let rest = rest.trim();
        if rest.is_empty() {
            return None;
        }

        let profile = crate::provider_catalog::openai_compatible_profile_by_id(prefix)?;
        Some((profile, rest))
    }

    /// Find the configured OpenAI-compatible profile that serves a bare model
    /// id, using the live route catalog as the source of truth.
    ///
    /// Route specs from the picker carry a `<profile>:<model>` prefix, but
    /// hand-typed `/model <id>` and saved sessions can carry the bare id. The
    /// active profile wins when several profiles serve the same id, so a
    /// re-select of the current model never silently hops endpoints.
    fn openai_compatible_profile_owning_model(
        &self,
        model: &str,
    ) -> Option<crate::provider_catalog::OpenAiCompatibleProfile> {
        let model = model.trim();
        if model.is_empty() {
            return None;
        }

        let active_profile_id = ProviderRegistry::new(self).active_compatible_profile_id();
        let mut fallback: Option<String> = None;
        for route in &self.fresh_routes_memo_entry().routes {
            if !route.available || route.model != model {
                continue;
            }
            let Some(profile_id) = route
                .api_method
                .strip_prefix("openai-compatible:")
                .map(str::trim)
                .filter(|profile_id| !profile_id.is_empty())
            else {
                continue;
            };
            if active_profile_id.as_deref() == Some(profile_id) {
                fallback = Some(profile_id.to_string());
                break;
            }
            if fallback.is_none() {
                fallback = Some(profile_id.to_string());
            }
        }

        crate::provider_catalog::openai_compatible_profile_by_id(&fallback?)
    }

    /// Return the active direct OpenAI-compatible runtime when its own catalog
    /// serves `model`. Bare model switches must stay on that runtime rather than
    /// rebinding the shared slot to native OpenRouter.
    fn active_openai_compatible_profile_serving_model(
        &self,
        model: &str,
    ) -> Option<Arc<dyn Provider>> {
        if self.active_provider() != ActiveProvider::OpenRouter {
            return None;
        }
        let provider = self.active_openrouter_execution_provider()?;
        if provider.supports_provider_routing_features() {
            return None;
        }
        let (_, api_method, _) = provider.direct_openai_compatible_route_parts()?;
        self.fresh_routes_memo_entry()
            .routes
            .iter()
            .any(|route| route.available && route.model == model && route.api_method == api_method)
            .then_some(provider)
    }

    /// Parse a `<name>:<model>` spec whose prefix is a user-defined named
    /// provider profile from config (`[providers.<name>]`). Built-in provider
    /// prefixes and catalog profile ids take precedence and never reach here.
    fn named_provider_profile_model_prefix(model: &str) -> Option<(String, String)> {
        let (prefix, rest) = model.split_once(':')?;
        if explicit_model_provider_prefix(model).is_some()
            || model.split_once(':').is_some_and(|(method, _)| {
                jcode_provider_core::oauth_account_label(method).is_some()
            })
            || Self::openai_compatible_model_prefix(model).is_some()
        {
            return None;
        }
        let prefix = prefix.trim();
        let rest = rest.trim();
        if prefix.is_empty() || rest.is_empty() {
            return None;
        }
        crate::config::config()
            .providers
            .contains_key(prefix)
            .then(|| (prefix.to_string(), rest.to_string()))
    }

    /// Resolve a picker-emitted model string for a named provider profile
    /// back to the raw model id. `named_provider_profile_routes` puts the
    /// model's `display_name` in the route when one is configured, so the
    /// picker hands us the label. The anthropic runtime only accepts raw ids
    /// (its profile model list is built from `id` + `default_model`), and the
    /// OpenRouter-compatible runtime resolves labels internally; this gives
    /// the anthropic path the same reverse lookup.
    fn resolve_named_profile_display_model(
        config: &crate::config::NamedProviderConfig,
        model: &str,
    ) -> String {
        let wanted = model.trim().to_ascii_lowercase();
        if config
            .models
            .iter()
            .any(|entry| entry.id.eq_ignore_ascii_case(&wanted))
        {
            return model.trim().to_string();
        }
        config
            .models
            .iter()
            .find_map(|entry| {
                entry
                    .display_name
                    .as_ref()
                    .filter(|name| name.trim().eq_ignore_ascii_case(&wanted))
                    .map(|_| entry.id.clone())
            })
            .unwrap_or_else(|| model.trim().to_string())
    }

    /// Bind (or reuse) the runtime for a named config provider profile and
    /// select `model` on it (issue #444).
    fn set_model_on_named_provider_profile(&self, profile_name: &str, model: &str) -> Result<()> {
        let model = model.trim();
        if model.is_empty() {
            anyhow::bail!("Model cannot be empty");
        }
        let config = crate::config::config()
            .providers
            .get(profile_name)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("Unknown provider profile '{}'", profile_name))?;

        if matches!(
            config.provider_type,
            crate::config::NamedProviderType::AnthropicCompatible
        ) {
            let raw_model = Self::resolve_named_profile_display_model(&config, model);
            let provider = match self
                .anthropic_provider()
                .filter(|p| p.named_provider_profile_id().as_deref() == Some(profile_name))
            {
                Some(existing) => existing,
                None => registry::instantiate_named_anthropic_profile(profile_name)?,
            };
            provider.set_model(&raw_model)?;
            *self.anthropic.write().unwrap_or_else(|p| p.into_inner()) = Some(provider);
            self.clear_active_openai_compatible_profile();
            self.set_active_provider(ActiveProvider::Claude);
            return Ok(());
        }

        let expected_api_method = format!("openai-compatible:{}", profile_name);
        let registry = ProviderRegistry::new(self);
        let provider = {
            let existing = registry
                .compatible_profile(profile_name)
                .filter(|provider| {
                    provider
                        .direct_openai_compatible_route_parts()
                        .map(|(_provider, api_method, _detail)| api_method == expected_api_method)
                        .unwrap_or(false)
                });
            if let Some(provider) = existing {
                provider
            } else {
                let provider = external::instantiate_openrouter_runtime(
                    external::OpenRouterRuntimeSpec::NamedProfile {
                        name: profile_name.to_string(),
                        config: Box::new(config),
                    },
                )?;
                registry
                    .install_compatible_profile(profile_name.to_string(), Arc::clone(&provider));
                provider
            }
        };
        provider.set_model(model)?;
        registry.set_active_compatible_profile(profile_name.to_string());
        self.set_active_provider(ActiveProvider::OpenRouter);
        Ok(())
    }

    fn set_model_on_provider(&self, provider: ActiveProvider, model: &str) -> Result<()> {
        self.set_model_on_provider_with_credential_modes(provider, model, None, None)
    }

    /// Bind the shared OpenAI-compatible slot to the managed jcode endpoint.
    ///
    /// Subscription model ids intentionally overlap with direct Anthropic and
    /// OpenAI ids. A picker selection therefore cannot be reduced to a bare
    /// model name: doing so lets `set_model`'s family heuristic spend the
    /// user's unrelated provider credentials instead of their subscription.
    fn set_model_on_jcode_subscription(&self, model: &str) -> Result<()> {
        let model = model.trim();
        if model.is_empty() {
            anyhow::bail!("Model cannot be empty");
        }
        models::ensure_model_allowed_for_subscription(model)?;
        crate::subscription_catalog::apply_runtime_env();
        crate::provider::activation::ProviderActivation::jcode_subscription(model).apply_env()?;

        // Always construct a fresh environment-derived runtime. Reusing the
        // slot is unsafe because it may currently be OpenRouter or another
        // OpenAI-compatible profile with different credentials and endpoint.
        let runtime =
            external::instantiate_openrouter_runtime(external::OpenRouterRuntimeSpec::Default)?;
        runtime.set_model(model)?;
        let identity = runtime.direct_openai_compatible_route_parts();
        if !identity.as_ref().is_some_and(|(_, api_method, _)| {
            ModelRouteApiMethod::parse(api_method) == ModelRouteApiMethod::JcodeSubscription
        }) {
            anyhow::bail!(
                "Refusing to select jcode subscription: managed runtime identity was not established"
            );
        }

        *self
            .openrouter
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(runtime);
        self.clear_active_openai_compatible_profile();
        self.set_active_provider(ActiveProvider::OpenRouter);
        Ok(())
    }

    fn set_model_on_provider_with_credential_modes(
        &self,
        provider: ActiveProvider,
        model: &str,
        openai_credential_mode: Option<openai::OpenAICredentialMode>,
        anthropic_credential_mode: Option<anthropic::AnthropicCredentialMode>,
    ) -> Result<()> {
        let model = model.trim();
        if model.is_empty() {
            anyhow::bail!("Model cannot be empty");
        }

        self.reconcile_auth_if_provider_missing(provider);

        match provider {
            ActiveProvider::Claude => {
                let switching_from_named_anthropic = self
                    .anthropic_provider()
                    .and_then(|p| p.named_provider_profile_id())
                    .is_some()
                    || jcode_env::var("JCODE_NAMED_PROVIDER_PROFILE")
                        .ok()
                        .and_then(|name| crate::config::config().providers.get(&name))
                        .is_some_and(|p| {
                            matches!(
                                p.provider_type,
                                crate::config::NamedProviderType::AnthropicCompatible
                            )
                        });
                if switching_from_named_anthropic {
                    let _env_guard = registry::ANTHROPIC_PROFILE_ENV_LOCK
                        .lock()
                        .unwrap_or_else(|p| p.into_inner());
                    crate::env::remove_var("JCODE_NAMED_PROVIDER_PROFILE");
                    crate::env::remove_var("JCODE_PROVIDER_PROFILE_ACTIVE");
                    crate::env::remove_var("JCODE_PROVIDER_PROFILE_NAME");
                    crate::provider_catalog::clear_anthropic_profile_env();
                    crate::env::set_var(
                        "JCODE_RUNTIME_PROVIDER",
                        match anthropic_credential_mode {
                            Some(anthropic::AnthropicCredentialMode::ApiKey) => "anthropic-api",
                            Some(anthropic::AnthropicCredentialMode::OAuth) => "claude-oauth",
                            Some(anthropic::AnthropicCredentialMode::Auto) | None => "claude",
                        },
                    );
                    let official = external::instantiate_expected_external_provider(
                        external::ANTHROPIC_RUNTIME,
                    )
                    .ok_or_else(|| anyhow::anyhow!("Anthropic runtime is not registered"))?;
                    *self.anthropic.write().unwrap_or_else(|p| p.into_inner()) = Some(official);
                }
                crate::provider_catalog::clear_anthropic_profile_env();
                let model = model_name_for_provider(provider, model);
                if let Some(anthropic) = self.anthropic_provider() {
                    if let Some(mode) = anthropic_credential_mode {
                        anthropic.set_credential_mode(mode)?;
                    }
                    anthropic.set_model(&model)?;
                } else {
                    anyhow::bail!(
                        "Claude credentials not available. Run `jcode login --provider claude` first."
                    );
                }
                self.set_active_provider(ActiveProvider::Claude);
                Ok(())
            }
            ActiveProvider::OpenAI => {
                let Some(openai) = self.openai_provider() else {
                    // No OpenAI runtime: still run the same model-name
                    // validation the runtime itself would. A cross-provider
                    // model under a forced/locked OpenAI selection must report
                    // the real problem (wrong model family), not demand a
                    // login that would never make the model valid. Keeps the
                    // error independent of which credentials exist on disk.
                    if !known_openai_model_ids().iter().any(|known| known == model) {
                        anyhow::bail!(
                            "Unsupported OpenAI model '{}'. Use /model to choose from the models available to your account.",
                            model
                        );
                    }
                    anyhow::bail!(
                        "OpenAI credentials not available. Run `jcode login --provider openai` first."
                    );
                };
                if let Some(mode) = openai_credential_mode {
                    openai.set_credential_mode(mode)?;
                }
                openai.set_model(model)?;
                self.set_active_provider(ActiveProvider::OpenAI);
                Ok(())
            }
            ActiveProvider::Copilot => {
                let Some(copilot) = self.copilot_provider() else {
                    anyhow::bail!(
                        "GitHub Copilot credentials not available. Run `jcode login --provider copilot` first."
                    );
                };
                copilot.set_model(model)?;
                self.set_active_provider(ActiveProvider::Copilot);
                Ok(())
            }
            ActiveProvider::Antigravity => {
                let Some(antigravity) = self.antigravity_provider() else {
                    anyhow::bail!(
                        "Antigravity credentials not available. Run `jcode login --provider antigravity` first."
                    );
                };
                antigravity.set_model(model)?;
                self.set_active_provider(ActiveProvider::Antigravity);
                Ok(())
            }
            ActiveProvider::Gemini => {
                let Some(gemini) = self.gemini_provider() else {
                    anyhow::bail!(
                        "Gemini credentials not available. Run `jcode login --provider gemini` first."
                    );
                };
                gemini.set_model(model)?;
                self.set_active_provider(ActiveProvider::Gemini);
                Ok(())
            }
            ActiveProvider::Cursor => {
                let Some(cursor) = self.cursor_provider() else {
                    anyhow::bail!(
                        "Cursor credentials not available. Run `jcode login --provider cursor` first."
                    );
                };
                cursor.set_model(model)?;
                self.set_active_provider(ActiveProvider::Cursor);
                Ok(())
            }
            ActiveProvider::Bedrock => {
                let Some(bedrock) = self.bedrock_provider() else {
                    anyhow::bail!(
                        "AWS Bedrock credentials not available. Configure AWS credentials and region first."
                    );
                };
                bedrock.set_model(model)?;
                self.set_active_provider(ActiveProvider::Bedrock);
                Ok(())
            }
            ActiveProvider::OpenRouter => {
                if let Some(active_profile) =
                    self.active_openai_compatible_profile_serving_model(model)
                {
                    active_profile.set_model(model)?;
                    self.set_active_provider(ActiveProvider::OpenRouter);
                    return Ok(());
                }

                // Rebind a slot left flavored as a *known catalog profile*
                // runtime by startup profile env (e.g. a Cerebras login applied
                // globally) so an OpenRouter switch reaches the real aggregator.
                // A *custom* OpenAI-compatible endpoint owns the slot
                // legitimately: its model IDs are provider-local and must not
                // be re-routed (or fail on missing OPENROUTER_API_KEY).
                let needs_rebind = match self.openrouter_provider().as_deref() {
                    None => true,
                    Some(provider) => {
                        provider.direct_openai_compatible_route_parts().is_some_and(
                            |(_, api_method, _)| {
                                ModelRouteApiMethod::parse(&api_method)
                                    == ModelRouteApiMethod::JcodeSubscription
                            },
                        ) || (!provider.supports_provider_routing_features()
                            && provider
                                .direct_openai_compatible_route_parts()
                                .and_then(|(_provider, api_method, _detail)| {
                                    api_method
                                    .strip_prefix("openai-compatible:")
                                    .map(str::trim)
                                    .and_then(
                                        crate::provider_catalog::openai_compatible_profile_by_id,
                                    )
                                })
                                .map(|profile| {
                                    profile.id != crate::provider_catalog::OPENAI_COMPAT_PROFILE.id
                                })
                                .unwrap_or(false))
                    }
                };
                let (openrouter, install_openrouter) = if needs_rebind {
                    let openrouter = external::instantiate_openrouter_runtime(
                        external::OpenRouterRuntimeSpec::OpenRouterApiKey,
                    )?;
                    (openrouter, true)
                } else {
                    let Some(openrouter) = self.openrouter_provider() else {
                        anyhow::bail!(
                            "OpenRouter/OpenAI-compatible credentials not available. Set the configured API key or run `jcode login --provider openrouter` first."
                        );
                    };
                    (openrouter, false)
                };
                openrouter.set_model(model)?;
                if install_openrouter {
                    *self
                        .openrouter
                        .write()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(openrouter);
                }
                self.clear_active_openai_compatible_profile();
                self.set_active_provider(ActiveProvider::OpenRouter);
                Ok(())
            }
        }
    }

    fn set_model_on_openai_compatible_profile(
        &self,
        profile: crate::provider_catalog::OpenAiCompatibleProfile,
        model: &str,
    ) -> Result<()> {
        let model = model.trim();
        if model.is_empty() {
            anyhow::bail!("Model cannot be empty");
        }
        let resolved = crate::provider_catalog::resolve_openai_compatible_profile(profile);
        if !crate::provider_catalog::openai_compatible_profile_is_configured(profile) {
            anyhow::bail!(
                "{} credentials not available. Run `jcode login --provider {}` first.",
                resolved.display_name,
                resolved.id,
            );
        }

        let profile_id = resolved.id.clone();
        let registry = ProviderRegistry::new(self);
        let provider = {
            let existing = registry.compatible_profile(&profile_id).filter(|provider| {
                provider
                    .direct_openai_compatible_route_parts()
                    .and_then(|(_provider, api_method, _detail)| {
                        api_method
                            .strip_prefix("openai-compatible:")
                            .map(|profile| profile.trim().to_string())
                    })
                    .as_deref()
                    == Some(profile_id.as_str())
            });
            if let Some(provider) = existing {
                provider
            } else {
                let provider = external::instantiate_openrouter_runtime(
                    external::OpenRouterRuntimeSpec::CompatibleProfile(profile),
                )?;
                registry.install_compatible_profile(profile_id.clone(), Arc::clone(&provider));
                provider
            }
        };
        provider.set_model(model)?;
        registry.set_active_compatible_profile(profile_id);
        self.set_active_provider(ActiveProvider::OpenRouter);
        Ok(())
    }

    fn should_replace_openrouter_after_auth_change(
        existing: &dyn Provider,
        candidate: &dyn Provider,
    ) -> bool {
        if existing.supports_provider_routing_features()
            != candidate.supports_provider_routing_features()
        {
            return false;
        }

        let existing_direct = existing
            .direct_openai_compatible_route_parts()
            .map(|(_provider, api_method, _detail)| api_method);
        let candidate_direct = candidate
            .direct_openai_compatible_route_parts()
            .map(|(_provider, api_method, _detail)| api_method);

        existing_direct == candidate_direct
    }

    fn handle_auth_changed(&self, preserve_existing_openrouter_profile: bool) {
        crate::logging::auth_event("auth_changed_received", "multi-provider", &[]);
        // Credentials feed route availability/pricing, so every memoized
        // catalog in the process is stale the moment auth changes.
        self.invalidate_routes_memo_globally();
        // Auth just changed, so discard any stale full/fast snapshots before
        // using cheap local probes to hot-initialize newly configured providers.
        crate::auth::AuthStatus::invalidate_cache();

        if self.anthropic_provider().is_none()
            && (crate::auth::claude::load_credentials().is_ok()
                || crate::provider_catalog::load_api_key_from_env_or_config(
                    "ANTHROPIC_API_KEY",
                    "anthropic.env",
                )
                .is_some())
        {
            crate::logging::info("Hot-initialized Anthropic provider after auth change");
            *self
                .anthropic
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                external::instantiate_expected_external_provider(external::ANTHROPIC_RUNTIME);
        }

        if let Some(openai) = self.openai_provider() {
            openai.reload_credentials();
        } else if crate::auth::codex::load_credentials().is_ok()
            && let Some(openai) =
                external::instantiate_expected_external_provider(external::OPENAI_RUNTIME)
        {
            crate::logging::info("Hot-initialized OpenAI provider after auth change");
            *self
                .openai
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(openai);
        }

        let current_openrouter_model = self.openrouter_provider().map(|existing| {
            let model = existing.model();
            existing
                .explicit_provider_pin_for_current_model()
                .map(|pin| format!("{model}@{pin}"))
                .unwrap_or(model)
        });
        if openrouter::has_credentials() {
            match external::instantiate_openrouter_runtime(external::OpenRouterRuntimeSpec::Default)
            {
                Ok(provider) => {
                    let should_install = if preserve_existing_openrouter_profile {
                        self.openrouter_provider()
                            .as_deref()
                            .map(|existing| {
                                Self::should_replace_openrouter_after_auth_change(
                                    existing,
                                    provider.as_ref(),
                                )
                            })
                            .unwrap_or(true)
                    } else {
                        true
                    };
                    if should_install {
                        if let Some(model) = current_openrouter_model.as_deref()
                            && let Err(error) = provider.set_model(model)
                        {
                            crate::logging::warn(&format!(
                                "Failed to preserve OpenRouter model routing after auth change: {error}"
                            ));
                        }
                        crate::logging::info(
                            "Hot-initialized OpenRouter/OpenAI-compatible provider after auth change",
                        );
                        *self
                            .openrouter
                            .write()
                            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(provider);
                    } else {
                        crate::logging::info(
                            "Preserved existing OpenRouter/OpenAI-compatible provider after unrelated auth change",
                        );
                    }
                }
                Err(e) => {
                    crate::logging::info(&format!(
                        "Failed to hot-initialize OpenRouter/OpenAI-compatible provider after auth change: {}",
                        e
                    ));
                }
            }
        }

        let already_has = self.copilot_provider().is_some();
        if !already_has {
            let status = crate::auth::AuthStatus::check_fast();
            // The composition-root factory schedules tier detection itself.
            if status.copilot_has_api_token
                && let Some(provider) =
                    external::instantiate_expected_external_provider(external::COPILOT_RUNTIME)
            {
                crate::logging::info("Hot-initialized Copilot API provider after login");
                *self
                    .copilot_api
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(provider);
            }
        }

        let already_has_antigravity = self.antigravity_provider().is_some();
        if !already_has_antigravity
            && crate::auth::antigravity::official_cli_available()
            && let Some(antigravity) =
                external::instantiate_expected_external_provider(external::ANTIGRAVITY_RUNTIME)
        {
            crate::logging::info("Hot-initialized Antigravity provider after login");
            *self
                .antigravity
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(antigravity);
        }

        let already_has_gemini = self.gemini_provider().is_some();
        if !already_has_gemini
            && crate::auth::gemini::load_tokens().is_ok()
            && let Some(gemini) =
                external::instantiate_expected_external_provider(external::GEMINI_RUNTIME)
        {
            crate::logging::info("Hot-initialized Gemini provider after login");
            *self
                .gemini
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(gemini);
        }

        let already_has_cursor = self.cursor_provider().is_some();
        if !already_has_cursor
            && crate::auth::AuthStatus::check_fast()
                .assessment_for_provider(crate::provider_catalog::CURSOR_LOGIN_PROVIDER)
                .is_available()
            && let Some(cursor) =
                external::instantiate_expected_external_provider(external::CURSOR_RUNTIME)
        {
            crate::logging::info("Hot-initialized Cursor provider after login");
            *self
                .cursor
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(cursor);
        }

        let already_has_cursor_acp = self.cursor_acp_provider().is_some();
        if !already_has_cursor_acp
            && let Some(cursor_acp) =
                external::instantiate_expected_external_provider(external::CURSOR_ACP_RUNTIME)
        {
            crate::logging::info("Hot-initialized Cursor ACP provider after login");
            *self
                .cursor_acp
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(cursor_acp);
        }

        let already_has_bedrock = self.bedrock_provider().is_some();
        if !already_has_bedrock && bedrock::BedrockProvider::has_credentials() {
            crate::logging::info("Hot-initialized AWS Bedrock provider after login");
            *self
                .bedrock
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                Some(Arc::new(new_bedrock_provider()));
        }

        let registry = ProviderRegistry::new(self);
        if crate::auth::grok_build::has_cached_login()
            && registry.compatible_profile(GROK_BUILD_PROFILE_ID).is_none()
            && let Some(grok) =
                external::instantiate_expected_external_provider(external::GROK_BUILD_RUNTIME)
        {
            crate::logging::info("Hot-initialized Grok Build provider after login");
            registry.install_compatible_profile(GROK_BUILD_PROFILE_ID, grok);
        }

        if let Some(anthropic) = self.anthropic_provider() {
            self.spawn_post_auth_model_refresh(anthropic, "Anthropic");
        }
        if let Some(openai) = self.openai_provider() {
            self.spawn_post_auth_model_refresh(openai, "OpenAI");
        }
        if let Some(antigravity) = self.antigravity_provider() {
            self.spawn_post_auth_model_refresh(antigravity, "Antigravity");
        }
        if let Some(gemini) = self.gemini_provider() {
            self.spawn_post_auth_model_refresh(gemini, "Gemini");
        }
        if let Some(cursor) = self.cursor_provider() {
            self.spawn_post_auth_model_refresh(cursor, "Cursor");
        }
        if let Some(openrouter) = self.openrouter_provider() {
            self.spawn_post_auth_model_refresh(openrouter, "OpenRouter");
        }
        if let Some(bedrock) = self.bedrock_provider() {
            self.spawn_post_auth_model_refresh(bedrock, "AWS Bedrock");
        }
        if let Some(grok) = ProviderRegistry::new(self).compatible_profile(GROK_BUILD_PROFILE_ID) {
            self.spawn_post_auth_model_refresh(grok, "Grok Build");
        }
        crate::logging::auth_event("auth_changed_completed", "multi-provider", &[]);
    }

    pub(super) fn set_config_default_model(
        &self,
        model: &str,
        default_provider: Option<&str>,
    ) -> Result<()> {
        let model = model.trim();
        if model.is_empty() {
            anyhow::bail!("Model cannot be empty");
        }

        // The model picker persists default_model as a full model spec that
        // may carry an explicit provider/credential prefix (e.g.
        // `claude-api:claude-fable-5`). Provider-local `set_model`
        // implementations validate bare model ids, so a prefixed spec must go
        // through the canonical prefix-aware path. Handing the raw spec to a
        // single provider would make it reject the id and silently keep its
        // fallback default model.
        if model.starts_with("cursor-acp:")
            || explicit_model_provider_prefix(model).is_some()
            || model.split_once(':').is_some_and(|(method, _)| {
                jcode_provider_core::oauth_account_label(method).is_some()
            })
            || Self::openai_compatible_model_prefix(model).is_some()
        {
            return self.set_model(model);
        }

        if default_provider.is_some_and(|provider| {
            provider
                .trim()
                .eq_ignore_ascii_case(external::CURSOR_ACP_RUNTIME)
        }) {
            return self.set_model_on_cursor_acp(model);
        }

        // A configured default_provider is a routing decision, not just a
        // startup hint. Treat default_model as provider-local when the config
        // names a concrete provider/profile so global model-name heuristics
        // cannot undo that decision. This is especially important for
        // OpenAI-compatible gateways whose model IDs often look like built-in
        // OpenAI, Anthropic, or OpenRouter models.
        if let Some(pref) = default_provider.and_then(|pref| {
            let trimmed = pref.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        }) && let Some(selection) =
            Self::resolve_config_provider_selection(pref, crate::config::config())
        {
            // A known OpenAI-compatible catalog profile (deepseek, zai, ...)
            // must be handled profile-locally. Its `active_provider()` maps to
            // the shared OpenRouter slot, but routing through the generic
            // OpenRouter path would trigger the OpenRouter rebind logic, which
            // replaces the profile runtime with a plain OpenRouter API-key
            // runtime and fails when OPENROUTER_API_KEY is not configured --
            // silently dropping the configured default (issue #448).
            if let selection::ConfigProviderSelection::OpenAiCompatibleProfile(profile_id) =
                &selection
                && let Some(profile) =
                    crate::provider_catalog::openai_compatible_profile_by_id(profile_id)
            {
                return self.set_model_on_openai_compatible_profile(profile, model);
            }

            // Same reasoning for user-defined named provider profiles from
            // config: bind the named profile runtime directly instead of the
            // generic OpenRouter slot path.
            if let selection::ConfigProviderSelection::NamedProfile(profile_name, _) = &selection {
                return self.set_model_on_named_provider_profile(profile_name, model);
            }

            // A dual-auth config provider key (`anthropic-api`, `claude-oauth`,
            // `openai-api`, ...) also pins the OAuth-vs-API credential. Carry
            // that through so the active credential -- and every surface that
            // reads it (header auth tag, model picker) -- matches the route the
            // user configured, instead of leaving the provider in Auto mode
            // (which prefers OAuth) and silently mislabeling an API default.
            //
            // Bare provider keys (`claude`, `anthropic`, `openai`) intentionally
            // do NOT pin a credential: they keep Auto mode (so an API-only user
            // with `default_provider = "claude"` still resolves their key
            // instead of failing to load absent OAuth credentials).
            let pinned = jcode_provider_core::AuthRoute::parse_explicit_credential_prefix(pref);
            let anthropic_credential_mode = pinned.and_then(|route| {
                matches!(
                    route.provider,
                    jcode_provider_core::DualAuthProvider::Anthropic
                )
                .then(|| match route.mode {
                    jcode_provider_core::AuthMode::ApiKey => {
                        anthropic::AnthropicCredentialMode::ApiKey
                    }
                    jcode_provider_core::AuthMode::Oauth => {
                        anthropic::AnthropicCredentialMode::OAuth
                    }
                })
            });
            let openai_credential_mode = pinned.and_then(|route| {
                matches!(
                    route.provider,
                    jcode_provider_core::DualAuthProvider::OpenAI
                )
                .then(|| match route.mode {
                    jcode_provider_core::AuthMode::ApiKey => openai::OpenAICredentialMode::ApiKey,
                    jcode_provider_core::AuthMode::Oauth => openai::OpenAICredentialMode::OAuth,
                })
            });
            return self.set_model_on_provider_with_credential_modes(
                selection.active_provider(),
                model,
                openai_credential_mode,
                anthropic_credential_mode,
            );
        }

        self.set_model(model)
    }

    fn fork_model_switch_request(&self, active: ActiveProvider, current_model: &str) -> String {
        if let Some(label) = self.selected_account_for_provider(active) {
            let method = if active == ActiveProvider::Claude {
                "claude-oauth"
            } else {
                "openai-oauth"
            };
            return format!("{method}@{label}:{current_model}");
        }
        let prefix = match active {
            ActiveProvider::Claude => {
                if let Some(anthropic) = self.anthropic_provider() {
                    if let Some(profile_id) = anthropic.named_provider_profile_id() {
                        return format!("{profile_id}:{current_model}");
                    }
                    anthropic
                        .credential_mode()
                        .auth_route(jcode_provider_core::DualAuthProvider::Anthropic)
                        .map(|route| route.model_prefix())
                        .unwrap_or("claude")
                } else {
                    "claude"
                }
            }
            ActiveProvider::OpenAI => {
                if let Some(openai) = self.openai_provider() {
                    openai
                        .credential_mode()
                        .auth_route(jcode_provider_core::DualAuthProvider::OpenAI)
                        .map(|route| route.model_prefix())
                        .unwrap_or("openai")
                } else {
                    "openai"
                }
            }
            ActiveProvider::Copilot => "copilot",
            ActiveProvider::Antigravity => "antigravity",
            ActiveProvider::Gemini => "gemini",
            ActiveProvider::Cursor => "cursor",
            ActiveProvider::Bedrock => "bedrock",
            ActiveProvider::OpenRouter => {
                if let Some(openrouter) = self.active_openrouter_execution_provider()
                    && let Some((_provider, api_method, _detail)) =
                        openrouter.direct_openai_compatible_route_parts()
                    && let Some(profile_id) = api_method
                        .strip_prefix("openai-compatible:")
                        .map(str::trim)
                        .filter(|profile_id| !profile_id.is_empty())
                {
                    return format!("{profile_id}:{current_model}");
                }
                if let Some(openrouter) = self.openrouter_provider()
                    && let Some(provider_pin) = openrouter.explicit_provider_pin_for_current_model()
                {
                    return format!("openrouter:{current_model}@{provider_pin}");
                }
                "openrouter"
            }
        };
        format!("{prefix}:{current_model}")
    }
}

impl Default for MultiProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Provider for MultiProvider {
    fn set_working_dir(&self, dir: &std::path::Path) {
        if self.active_provider() == ActiveProvider::Antigravity
            && let Some(provider) = self.antigravity_provider()
        {
            provider.set_working_dir(dir);
        }
        self.bind_working_dir(dir);
    }

    fn owns_agent_loop(&self) -> bool {
        if self.active_external_provider().is_some() {
            return self
                .cursor_acp_provider()
                .is_some_and(|p| p.owns_agent_loop());
        }
        self.active_provider() == ActiveProvider::Antigravity
            && self
                .antigravity_provider()
                .is_some_and(|p| p.owns_agent_loop())
    }

    fn set_session_id(&self, session_id: &str) {
        self.bind_session_id(session_id);
    }

    fn catalog_sharing_identity(&self) -> Option<String> {
        Some(format!(
            "{:?}",
            (
                "multiprovider-v1",
                self.routes_memo_key(),
                pricing::auth_pricing_generation(),
                catalog_generation(),
                self.display_name(),
            )
        ))
    }
    async fn prewarm(&self, tools: &[ToolDefinition], system_static: &str) {
        if let Some(provider) = self.active_execution_provider() {
            self.bind_provider_session(provider.as_ref());
            provider.prewarm(tools, system_static).await;
        }
    }

    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        system: &str,
        resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        if self.owns_agent_loop() {
            let provider = self
                .antigravity_provider()
                .context("Antigravity ACP runtime unavailable")?;
            self.bind_provider_session(provider.as_ref());
            return provider
                .complete(messages, &[], "", resume_session_id)
                .await;
        }
        self.complete_with_failover(
            messages,
            tools,
            CompletionMode::Unified { system },
            resume_session_id,
        )
        .await
    }

    /// Split system prompt completion - delegates to underlying provider for better caching
    async fn complete_split(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        system_static: &str,
        system_dynamic: &str,
        resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        if self.owns_agent_loop() {
            let provider = self
                .antigravity_provider()
                .context("Antigravity ACP runtime unavailable")?;
            self.bind_provider_session(provider.as_ref());
            return provider
                .complete(messages, &[], "", resume_session_id)
                .await;
        }
        self.complete_with_failover(
            messages,
            tools,
            CompletionMode::Split {
                system_static,
                system_dynamic,
            },
            resume_session_id,
        )
        .await
    }

    fn name(&self) -> &str {
        if self.active_external_provider().is_some() {
            return "Cursor ACP";
        }
        match self.active_provider() {
            ActiveProvider::Claude => "Claude",
            ActiveProvider::OpenAI => "OpenAI",
            ActiveProvider::Copilot => "Copilot",
            ActiveProvider::Antigravity => "Antigravity",
            ActiveProvider::Gemini => "Gemini",
            ActiveProvider::Cursor => "Cursor",
            ActiveProvider::Bedrock => "Bedrock",
            ActiveProvider::OpenRouter => "OpenRouter",
        }
    }

    fn display_name(&self) -> String {
        if self.active_external_provider().is_some() {
            return self.name().to_string();
        }
        // The OpenRouter slot multiplexes the public aggregator and every
        // direct OpenAI-compatible profile (NVIDIA NIM, DeepSeek, ...). Ask the
        // active execution runtime for its own label so the UI reflects the
        // profile selected at runtime rather than the fixed "OpenRouter" name.
        if matches!(self.active_provider(), ActiveProvider::OpenRouter)
            && let Some(execution) = self.active_openrouter_execution_provider()
        {
            return execution.runtime_display_name();
        }
        self.name().to_string()
    }

    fn model(&self) -> String {
        if self.active_external_provider().is_some() {
            return self
                .cursor_acp_provider()
                .map(|p| p.model())
                .unwrap_or_else(|| "composer-2.5".to_string());
        }
        match self.active_provider() {
            ActiveProvider::Claude => self
                .anthropic_provider()
                .map(|p| p.model())
                .unwrap_or_else(|| jcode_provider_core::DEFAULT_CLAUDE_MODEL.to_string()),
            ActiveProvider::OpenAI => self
                .openai_provider()
                .map(|o| o.model())
                .unwrap_or_else(|| jcode_provider_core::DEFAULT_OPENAI_MODEL.to_string()),
            ActiveProvider::Copilot => self
                .copilot_provider()
                .map(|o| o.model())
                .unwrap_or_else(|| "claude-sonnet-4".to_string()),
            ActiveProvider::Antigravity => self
                .antigravity_provider()
                .map(|o| o.model())
                .unwrap_or_else(|| "default".to_string()),
            ActiveProvider::Gemini => self
                .gemini_provider()
                .map(|o| o.model())
                .unwrap_or_else(|| "gemini-2.5-pro".to_string()),
            ActiveProvider::Cursor => self
                .cursor_provider()
                .map(|o| o.model())
                .unwrap_or_else(|| "composer-2.5".to_string()),
            ActiveProvider::Bedrock => self
                .bedrock_provider()
                .map(|o| o.model())
                .unwrap_or_else(|| "anthropic.claude-3-5-sonnet-20241022-v2:0".to_string()),
            ActiveProvider::OpenRouter => self
                .active_openrouter_execution_provider()
                .map(|o| o.model())
                .unwrap_or_else(|| "anthropic/claude-sonnet-4".to_string()),
        }
    }

    fn explicit_provider_pin_for_current_model(&self) -> Option<String> {
        matches!(self.active_provider(), ActiveProvider::OpenRouter)
            .then(|| self.active_openrouter_execution_provider())
            .flatten()
            .and_then(|provider| provider.explicit_provider_pin_for_current_model())
    }

    fn active_resolved_credential(&self) -> Option<jcode_provider_core::ResolvedCredential> {
        use jcode_provider_core::ResolvedCredential;
        match self.active_provider() {
            ActiveProvider::Claude => {
                let anthropic = self.anthropic_provider()?;
                Some(match anthropic.credential_mode() {
                    anthropic::AnthropicCredentialMode::OAuth => ResolvedCredential::Oauth,
                    anthropic::AnthropicCredentialMode::ApiKey => ResolvedCredential::ApiKey,
                    // Auto prefers OAuth (Claude subscription) when available,
                    // otherwise falls back to the API key. Mirror that exactly.
                    anthropic::AnthropicCredentialMode::Auto => {
                        if crate::auth::claude::load_credentials().is_ok() {
                            ResolvedCredential::Oauth
                        } else {
                            ResolvedCredential::ApiKey
                        }
                    }
                })
            }
            ActiveProvider::OpenAI => {
                let openai = self.openai_provider()?;
                Some(match openai.credential_mode() {
                    openai::OpenAICredentialMode::OAuth => ResolvedCredential::Oauth,
                    openai::OpenAICredentialMode::ApiKey => ResolvedCredential::ApiKey,
                    // Auto resolves to OAuth first when available, otherwise API key.
                    openai::OpenAICredentialMode::Auto => {
                        if crate::auth::codex::load_oauth_credentials().is_ok() {
                            ResolvedCredential::Oauth
                        } else {
                            ResolvedCredential::ApiKey
                        }
                    }
                })
            }
            _ => None,
        }
    }

    fn credential_mode(&self) -> CredentialMode {
        let active = self.active_provider();
        match active {
            ActiveProvider::Claude => self
                .anthropic_provider()
                .map(|provider| provider.credential_mode())
                .unwrap_or(CredentialMode::Auto),
            ActiveProvider::OpenAI => self
                .openai_provider()
                .map(|provider| provider.credential_mode())
                .unwrap_or(CredentialMode::Auto),
            _ => CredentialMode::Auto,
        }
    }

    fn set_credential_mode(&self, mode: CredentialMode) -> Result<()> {
        let active = self.active_provider();
        match active {
            ActiveProvider::Claude => self
                .anthropic_provider()
                .ok_or_else(|| anyhow!("Anthropic provider is not configured"))?
                .set_credential_mode(mode)?,
            ActiveProvider::OpenAI => self
                .openai_provider()
                .ok_or_else(|| anyhow!("OpenAI provider is not configured"))?
                .set_credential_mode(mode)?,
            _ if mode == CredentialMode::Auto => return Ok(()),
            _ => anyhow::bail!(
                "Provider {} does not support OAuth/API-key credential selection",
                Self::provider_label(active)
            ),
        }
        self.set_active_provider(active);
        Ok(())
    }

    fn oauth_account_label(&self) -> Option<String> {
        self.selected_account_for_provider(self.active_provider())
    }

    fn serving_oauth_account_label(&self) -> Option<String> {
        match self.active_provider() {
            ActiveProvider::OpenAI => self
                .openai_provider()
                .and_then(|runtime| runtime.serving_oauth_account_label()),
            ActiveProvider::Claude => self
                .anthropic_provider()
                .and_then(|runtime| runtime.serving_oauth_account_label()),
            _ => None,
        }
    }

    fn active_oauth_account_email(&self) -> Option<String> {
        self.active_execution_provider()?
            .active_oauth_account_email()
    }

    fn set_oauth_account(&self, label: Option<&str>) -> Result<()> {
        let active = self.active_provider();
        if let Some(label) = label {
            let method = match active {
                ActiveProvider::Claude => "claude-oauth",
                ActiveProvider::OpenAI => "openai-oauth",
                _ => anyhow::bail!("This provider does not support saved OAuth accounts"),
            };
            return self.set_model_on_saved_account(method, label, &self.model());
        }
        let runtime = match active {
            ActiveProvider::Claude => self.anthropic_provider(),
            ActiveProvider::OpenAI => self.openai_provider(),
            _ => None,
        };
        if let Some(runtime) = runtime {
            runtime.set_oauth_account(None)?;
        }
        self.invalidate_routes_memo();
        Ok(())
    }

    fn active_explicit_credential(&self) -> Option<jcode_provider_core::ResolvedCredential> {
        use jcode_provider_core::ResolvedCredential;
        // Only report an *explicit* in-memory pin. Auto mode returns `None` so
        // callers fall back to their cheaper cached heuristic without forcing
        // a disk read on every frame. This stays in lockstep with
        // `active_resolved_credential`'s explicit arms above.
        match self.active_provider() {
            ActiveProvider::Claude => match self.anthropic_provider()?.credential_mode() {
                anthropic::AnthropicCredentialMode::OAuth => Some(ResolvedCredential::Oauth),
                anthropic::AnthropicCredentialMode::ApiKey => Some(ResolvedCredential::ApiKey),
                anthropic::AnthropicCredentialMode::Auto => None,
            },
            ActiveProvider::OpenAI => match self.openai_provider()?.credential_mode() {
                openai::OpenAICredentialMode::OAuth => Some(ResolvedCredential::Oauth),
                openai::OpenAICredentialMode::ApiKey => Some(ResolvedCredential::ApiKey),
                openai::OpenAICredentialMode::Auto => None,
            },
            _ => None,
        }
    }

    fn supports_video_input(&self) -> bool {
        self.active_execution_provider()
            .is_some_and(|p| p.supports_video_input())
    }

    fn supports_image_input(&self) -> bool {
        // A recorded runtime rejection is authoritative: the endpoint told us
        // this exact model cannot accept images, so both the outbound filter
        // and the turn loops must treat it as text-only even when the static
        // capability answer (default-true for direct OpenAI-compatible
        // endpoints) disagrees. The lookup is scoped the same way the
        // record is (concrete runtime identity for the multiplexed
        // OpenRouter slot), so a rejection on one endpoint never suppresses
        // images for another endpoint serving the same model name.
        let active = self.active_provider();
        let key = self.capability_key_for(active);
        if jcode_provider_core::image_capability::image_input_rejected(
            &key,
            &self.provider_model_for(active),
        ) {
            return false;
        }
        self.active_execution_provider()
            .is_some_and(|p| p.supports_image_input())
    }

    fn supports_deferred_tools(&self) -> bool {
        // Anthropic, OpenAI Responses, and the Gemini Developer API
        // Interactions path (tool retrieval) implement provider-native
        // deferred loading. Every other route receives an eager-only tool
        // list (see `complete_with_failover`).
        match self.active_provider() {
            ActiveProvider::Claude => self
                .anthropic_provider()
                .is_some_and(|provider| provider.supports_deferred_tools()),
            ActiveProvider::OpenAI => self
                .openai_provider()
                .is_some_and(|provider| provider.supports_deferred_tools()),
            ActiveProvider::Gemini => self
                .gemini_provider()
                .is_some_and(|provider| provider.supports_deferred_tools()),
            _ => false,
        }
    }

    fn set_model(&self, model: &str) -> Result<()> {
        self.spawn_anthropic_catalog_refresh_if_needed();
        self.spawn_openai_catalog_refresh_if_needed();
        self.spawn_cursor_acp_catalog_refresh_if_needed();
        // Model/profile switches change route availability details; rebuild
        // the catalog on next read instead of serving the memoized copy.
        self.invalidate_routes_memo();

        let requested_model = model.trim();
        if requested_model.is_empty() {
            anyhow::bail!("Model cannot be empty");
        }

        if let Some((prefix, target_model)) = requested_model.split_once(':')
            && let Some((method, label)) = prefix.split_once('@')
            && matches!(method, "claude-oauth" | "openai-oauth")
        {
            return self.set_model_on_saved_account(method, label, target_model);
        }
        // Bare model changes keep the selected login. Explicit generic routes
        // opt back into the normal active-account preference.
        if let Some((prefix, _)) = requested_model.split_once(':')
            && let Some(route) =
                jcode_provider_core::AuthRoute::parse_explicit_credential_prefix(prefix)
        {
            let runtime = match route.provider {
                jcode_provider_core::DualAuthProvider::Anthropic => self.anthropic_provider(),
                jcode_provider_core::DualAuthProvider::OpenAI => self.openai_provider(),
            };
            if let Some(runtime) = runtime {
                runtime.set_oauth_account(None)?;
            }
        }

        if let Some(target_model) = requested_model.strip_prefix("grok-build:") {
            let target_model = target_model.trim();
            if target_model.is_empty() {
                anyhow::bail!("Grok Build model cannot be empty");
            }
            let registry = ProviderRegistry::new(self);
            let provider = registry
                .compatible_profile(GROK_BUILD_PROFILE_ID)
                .or_else(|| {
                    external::instantiate_expected_external_provider(external::GROK_BUILD_RUNTIME)
                })
                .ok_or_else(|| anyhow!("Grok Build is not authenticated"))?;
            provider.set_model(target_model)?;
            registry.install_compatible_profile(GROK_BUILD_PROFILE_ID, provider);
            registry.set_active_compatible_profile(GROK_BUILD_PROFILE_ID);
            self.set_active_provider(ActiveProvider::OpenRouter);
            return Ok(());
        }

        // `jcode:<model>` is the explicit spec for the Jcode subscription
        // runtime. Without this it fell through to the active provider and
        // `--model jcode:gpt-5.5` silently stayed on the previous model.
        if let Some(target_model) = jcode_subscription_model_prefix(requested_model) {
            return self.set_model_on_jcode_subscription(target_model);
        }

        if let Some(model) = requested_model.strip_prefix("cursor-acp:") {
            return self.set_model_on_cursor_acp(model);
        }
        // Bare ids belong to the active external runtime, explicit routes do not.
        if self.active_external_provider().as_deref() == Some(external::CURSOR_ACP_RUNTIME)
            && explicit_model_provider_prefix(requested_model).is_none()
            && Self::named_provider_profile_model_prefix(requested_model).is_none()
            && !requested_model.contains('@')
            && Self::openai_compatible_model_prefix(requested_model).is_none()
        {
            return self.set_model_on_cursor_acp(requested_model);
        }

        if let Some((profile, target_model)) = Self::openai_compatible_model_prefix(requested_model)
        {
            return self.set_model_on_openai_compatible_profile(profile, target_model);
        }

        // User-defined named provider profiles from config (`[providers.<name>]`).
        // The model picker emits `<name>:<model>` specs for their routes
        // (issue #444), so the switch must bind that profile's runtime instead
        // of falling through to global model-name heuristics.
        if let Some((profile_name, target_model)) =
            Self::named_provider_profile_model_prefix(requested_model)
        {
            return self.set_model_on_named_provider_profile(&profile_name, &target_model);
        }

        // Provider-prefixed model names are explicit routing directives. They
        // must never silently fall through to another provider when the target
        // is unavailable.
        if let Some((target, prefix, target_model)) =
            explicit_model_provider_prefix(requested_model)
        {
            // The single canonical parser decides whether this prefix pins a
            // dual-auth credential (and which provider/mode). Bare `claude:` /
            // `openai:` prefixes route without pinning a credential.
            let pinned = jcode_provider_core::AuthRoute::parse_explicit_credential_prefix(prefix);
            let openai_credential_mode = pinned.and_then(|route| {
                matches!(
                    route.provider,
                    jcode_provider_core::DualAuthProvider::OpenAI
                )
                .then(|| match route.mode {
                    jcode_provider_core::AuthMode::ApiKey => openai::OpenAICredentialMode::ApiKey,
                    jcode_provider_core::AuthMode::Oauth => openai::OpenAICredentialMode::OAuth,
                })
            });
            let anthropic_credential_mode = pinned.and_then(|route| {
                matches!(
                    route.provider,
                    jcode_provider_core::DualAuthProvider::Anthropic
                )
                .then(|| match route.mode {
                    jcode_provider_core::AuthMode::ApiKey => {
                        anthropic::AnthropicCredentialMode::ApiKey
                    }
                    jcode_provider_core::AuthMode::Oauth => {
                        anthropic::AnthropicCredentialMode::OAuth
                    }
                })
            });
            if openai_credential_mode.is_some() || anthropic_credential_mode.is_some() {
                return self.set_model_on_provider_with_credential_modes(
                    target,
                    target_model,
                    openai_credential_mode,
                    anthropic_credential_mode,
                );
            }
            return self.set_model_on_provider(target, target_model);
        }

        // A custom OpenAI-compatible endpoint owns opaque, provider-local model
        // IDs. Keep unprefixed names on that active endpoint, even when they
        // resemble a globally known model family. Picker and slash-command
        // route specs carry explicit prefixes, so the branch above can switch
        // to any configured provider at any time.
        if self.active_provider() == ActiveProvider::OpenRouter
            && self
                .active_openrouter_execution_provider()
                .is_some_and(|provider| !provider.supports_provider_routing_features())
        {
            return self.set_model_on_provider(ActiveProvider::OpenRouter, requested_model);
        }

        // Normalize Copilot-style model names (dots -> hyphens) to canonical form.
        // e.g. "claude-opus-4.6" -> "claude-opus-4-6" so Anthropic accepts it.
        let model = if let Some(canonical) = normalize_copilot_model_name(requested_model) {
            canonical
        } else {
            requested_model
        };

        if let Some((base_model, provider_pin)) = model.rsplit_once('@')
            && !provider_pin.trim().is_empty()
            && let Some(openrouter_model) = openrouter_catalog_model_id(base_model)
        {
            return self.set_model_on_provider(
                ActiveProvider::OpenRouter,
                &format!("{}@{}", openrouter_model, provider_pin),
            );
        }

        // A runtime image-input rejection is scoped to the model that earned
        // it: a successful switch gives the new model a fresh capability
        // answer. The clear is deferred until the switch succeeds, because a
        // FAILED switch leaves the previous model active, and wiping its
        // capability restriction would let the very next request ship pixels
        // to the endpoint that just rejected them. Only the switched model's
        // own record is cleared; other sessions' rejections survive.
        let previous_capability_key = self.capability_key_for(self.active_provider());
        let previous_model = self.provider_model_for(self.active_provider());
        // Detect which provider an unprefixed model belongs to.
        let target_provider = provider_for_model(model);
        let result = if let Some(target_provider) = target_provider
            && let Some(target) = provider_from_model_key(target_provider)
        {
            self.set_model_on_provider(target, model)
        } else if let Some(profile) = self.openai_compatible_profile_owning_model(model) {
            // Bare ids from an OpenAI-compatible catalog (`celeris-1`,
            // `mimo-v2.5`, ...) match none of the built-in model-name
            // heuristics. Without this, `/model <bare-id>` fell through to
            // whichever provider happened to be active and failed with a
            // misleading "not supported by <active provider>" error.
            self.set_model_on_openai_compatible_profile(profile, model)
        } else {
            // Unknown model - try current provider.
            self.set_model_on_provider(self.active_provider(), model)
        };
        if result.is_ok() {
            jcode_provider_core::image_capability::clear_image_input_override_for_model(
                &previous_capability_key,
                &previous_model,
            );
        }
        result
    }

    fn set_route_selection(&self, selection: &RouteSelection) -> Result<()> {
        if selection.model.trim().is_empty() {
            anyhow::bail!("Model cannot be empty");
        }

        // The subscription is a distinct endpoint/auth runtime, not a model
        // alias. Handle its structured identity before converting other routes
        // back into their legacy string specs.
        if selection.runtime_key == RuntimeKey::JcodeSubscription {
            return self.set_model_on_jcode_subscription(&selection.model);
        }

        if selection.runtime_key == RuntimeKey::CursorAcp {
            return self.set_model_on_cursor_acp(&selection.model);
        }
        if matches!(selection.runtime_key, RuntimeKey::OpenRouter) {
            return self
                .set_model_on_provider(ActiveProvider::OpenRouter, &selection.routed_model_spec());
        }

        // Routing-prefix policy lives once in RouteSelection::routed_model_spec
        // so this orchestrator and every single-runtime provider agree on the
        // spec string. set_model then dispatches it to the right sub-provider.
        self.set_model(&selection.routed_model_spec())
    }

    fn available_models(&self) -> Vec<&'static str> {
        let mut models = Vec::new();
        models.extend_from_slice(ALL_CLAUDE_MODELS);
        models.extend_from_slice(ALL_OPENAI_MODELS);
        models
    }

    fn available_models_for_switching(&self) -> Vec<String> {
        if self.active_external_provider().is_some() {
            return self
                .cursor_acp_provider()
                .map(|p| p.available_models_for_switching())
                .unwrap_or_default();
        }
        match self.active_provider() {
            ActiveProvider::Claude => {
                if let Some(anthropic) = self.anthropic_provider() {
                    anthropic.available_models_for_switching()
                } else {
                    Vec::new()
                }
            }
            ActiveProvider::OpenAI => self
                .openai_provider()
                .map(|openai| openai.available_models_for_switching())
                .unwrap_or_default(),
            ActiveProvider::Copilot => self
                .copilot_provider()
                .map(|copilot| copilot.available_models_for_switching())
                .unwrap_or_default(),
            ActiveProvider::Antigravity => self
                .antigravity_provider()
                .map(|antigravity| antigravity.available_models_for_switching())
                .unwrap_or_default(),
            ActiveProvider::Gemini => self
                .gemini_provider()
                .map(|gemini| gemini.available_models_for_switching())
                .unwrap_or_default(),
            ActiveProvider::Cursor => self
                .cursor_provider()
                .map(|cursor| cursor.available_models_for_switching())
                .unwrap_or_default(),
            ActiveProvider::Bedrock => self
                .bedrock_provider()
                .map(|bedrock| bedrock.available_models_for_switching())
                .unwrap_or_default(),
            ActiveProvider::OpenRouter => self
                .active_openrouter_execution_provider()
                .map(|openrouter| openrouter.available_models_for_switching())
                .unwrap_or_default(),
        }
    }

    fn available_models_display(&self) -> Vec<String> {
        self.fresh_routes_memo_entry().listable_models.clone()
    }

    fn available_providers_for_model(&self, model: &str) -> Vec<String> {
        if let Some(model) = openrouter_catalog_model_id(model)
            && let Some(openrouter) = self.openrouter_provider()
        {
            return openrouter.available_providers_for_model(&model);
        }
        Vec::new()
    }

    fn provider_details_for_model(&self, model: &str) -> Vec<(String, String)> {
        if let Some(model) = openrouter_catalog_model_id(model)
            && let Some(openrouter) = self.openrouter_provider()
        {
            return openrouter.provider_details_for_model(&model);
        }
        Vec::new()
    }

    fn preferred_provider(&self) -> Option<String> {
        if let Some(openrouter) = self.openrouter_provider()
            && matches!(
                *self
                    .active
                    .read()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
                ActiveProvider::OpenRouter
            )
        {
            return openrouter.preferred_provider();
        }
        None
    }

    fn model_catalog_snapshot(&self) -> jcode_provider_core::ModelCatalogSnapshot {
        let entry = self.fresh_routes_memo_entry();
        jcode_provider_core::ModelCatalogSnapshot::new(
            Some(self.display_name()),
            Some(self.model()),
            entry.listable_models.clone(),
            entry.routes.clone(),
        )
    }

    fn model_routes(&self) -> Vec<ModelRoute> {
        self.fresh_routes_memo_entry().routes.clone()
    }

    fn model_capabilities_need_refresh(&self) -> bool {
        matches!(self.active_provider(), ActiveProvider::OpenAI)
            && self
                .openai_provider()
                .is_some_and(|provider| provider.model_capabilities_need_refresh())
    }

    async fn prefetch_models(&self) -> Result<()> {
        self.refresh_catalogs(false).await
    }

    async fn refresh_model_catalog(&self) -> Result<ModelCatalogRefreshSummary> {
        let before_models = self.available_models_display();
        let before_routes = self.model_routes();
        self.refresh_catalogs(true).await?;
        Ok(summarize_model_catalog_refresh(
            before_models,
            self.available_models_display(),
            before_routes,
            self.model_routes(),
        ))
    }

    fn on_auth_changed(&self) {
        self.handle_auth_changed(false);
    }

    fn on_auth_changed_preserve_current_provider(&self) {
        self.handle_auth_changed(true);
    }

    fn auth_model_refresh_pending(&self) -> bool {
        self.post_auth_refreshes_pending
            .load(std::sync::atomic::Ordering::Acquire)
            > 0
    }

    async fn invalidate_credentials(&self) {
        if let Some(anthropic) = self.anthropic_provider() {
            anthropic.invalidate_credentials().await;
        }
        if let Some(openai) = self.openai_provider() {
            openai.invalidate_credentials().await;
        }
    }

    fn handles_tools_internally(&self) -> bool {
        if self.active_external_provider().is_some() {
            return self
                .cursor_acp_provider()
                .map(|p| p.handles_tools_internally())
                .unwrap_or(false);
        }
        match self.active_provider() {
            // Direct API does not handle tools internally; jcode executes them.
            ActiveProvider::Claude => false,
            ActiveProvider::OpenAI => self
                .openai_provider()
                .map(|o| o.handles_tools_internally())
                .unwrap_or(false),
            ActiveProvider::Copilot => self
                .copilot_provider()
                .map(|o| o.handles_tools_internally())
                .unwrap_or(false),
            ActiveProvider::Antigravity => false,
            ActiveProvider::Gemini => false,
            ActiveProvider::Cursor => self
                .cursor_provider()
                .map(|o| o.handles_tools_internally())
                .unwrap_or(false),
            ActiveProvider::Bedrock => false, // jcode executes Bedrock tool calls
            ActiveProvider::OpenRouter => false, // jcode executes tools
        }
    }

    fn reasoning_effort(&self) -> Option<String> {
        if self.active_external_provider().is_some() {
            return self
                .cursor_acp_provider()
                .and_then(|provider| provider.reasoning_effort());
        }
        match self.active_provider() {
            ActiveProvider::Claude => self
                .anthropic_provider()
                .and_then(|provider| provider.reasoning_effort()),
            ActiveProvider::OpenAI => self.openai_provider().and_then(|o| o.reasoning_effort()),
            ActiveProvider::Antigravity => self
                .antigravity_provider()
                .and_then(|a| a.reasoning_effort()),
            ActiveProvider::Copilot => self.copilot_provider().and_then(|o| o.reasoning_effort()),
            ActiveProvider::OpenRouter => self
                .active_openrouter_execution_provider()
                .and_then(|o| o.reasoning_effort()),
            _ => None,
        }
    }

    fn effective_reasoning_effort(&self) -> Option<String> {
        if self.active_external_provider().is_some() {
            return self
                .cursor_acp_provider()
                .and_then(|p| p.effective_reasoning_effort());
        }
        match self.active_provider() {
            ActiveProvider::Claude => self
                .anthropic_provider()
                .and_then(|provider| provider.effective_reasoning_effort()),
            ActiveProvider::OpenAI => self
                .openai_provider()
                .and_then(|o| o.effective_reasoning_effort()),
            ActiveProvider::Antigravity => self
                .antigravity_provider()
                .and_then(|a| a.effective_reasoning_effort()),
            ActiveProvider::Copilot => self
                .copilot_provider()
                .and_then(|o| o.effective_reasoning_effort()),
            ActiveProvider::OpenRouter => self
                .active_openrouter_execution_provider()
                .and_then(|o| o.effective_reasoning_effort()),
            _ => None,
        }
    }

    fn set_reasoning_effort(&self, effort: &str) -> Result<()> {
        if self.active_external_provider().is_some() {
            return self
                .cursor_acp_provider()
                .ok_or_else(|| anyhow::anyhow!("Cursor ACP provider not available"))?
                .set_reasoning_effort(effort);
        }
        match self.active_provider() {
            ActiveProvider::Claude => self
                .anthropic_provider()
                .ok_or_else(|| anyhow::anyhow!("Anthropic provider not available"))?
                .set_reasoning_effort(effort),
            ActiveProvider::OpenAI => self
                .openai_provider()
                .ok_or_else(|| anyhow::anyhow!("OpenAI provider not available"))?
                .set_reasoning_effort(effort),
            ActiveProvider::Antigravity => self
                .antigravity_provider()
                .ok_or_else(|| anyhow::anyhow!("Antigravity provider not available"))?
                .set_reasoning_effort(effort),
            ActiveProvider::Copilot => self
                .copilot_provider()
                .ok_or_else(|| anyhow::anyhow!("Copilot provider not available"))?
                .set_reasoning_effort(effort),
            ActiveProvider::OpenRouter => self
                .active_openrouter_execution_provider()
                .ok_or_else(|| anyhow::anyhow!("OpenAI-compatible provider not available"))?
                .set_reasoning_effort(effort),
            _ => Err(anyhow::anyhow!(
                "Reasoning effort is only supported for OpenAI, Anthropic, Antigravity, and compatible reasoning models"
            )),
        }
    }

    fn available_efforts(&self) -> Vec<&'static str> {
        if self.active_external_provider().is_some() {
            return self
                .cursor_acp_provider()
                .map(|provider| provider.available_efforts())
                .unwrap_or_default();
        }
        match self.active_provider() {
            ActiveProvider::Claude => self
                .anthropic_provider()
                .map(|provider| provider.available_efforts())
                .unwrap_or_default(),
            ActiveProvider::OpenAI => self
                .openai_provider()
                .map(|o| o.available_efforts())
                .unwrap_or_default(),
            ActiveProvider::Antigravity => self
                .antigravity_provider()
                .map(|a| a.available_efforts())
                .unwrap_or_default(),
            ActiveProvider::OpenRouter => self
                .active_openrouter_execution_provider()
                .map(|o| o.available_efforts())
                .unwrap_or_default(),
            ActiveProvider::Copilot => match self.copilot_provider() {
                Some(provider) => provider.available_efforts(),
                None => vec![],
            },
            _ => vec![],
        }
    }

    fn service_tier(&self) -> Option<String> {
        match self.active_provider() {
            ActiveProvider::Claude => self.anthropic_provider().and_then(|a| a.service_tier()),
            ActiveProvider::OpenAI => self.openai_provider().and_then(|o| o.service_tier()),
            ActiveProvider::Cursor => self.cursor_provider().and_then(|c| c.service_tier()),
            _ => None,
        }
    }

    fn set_service_tier(&self, service_tier: &str) -> Result<()> {
        match self.active_provider() {
            ActiveProvider::Claude => self
                .anthropic_provider()
                .ok_or_else(|| anyhow::anyhow!("Anthropic provider not available"))?
                .set_service_tier(service_tier),
            ActiveProvider::OpenAI => self
                .openai_provider()
                .ok_or_else(|| anyhow::anyhow!("OpenAI provider not available"))?
                .set_service_tier(service_tier),
            ActiveProvider::Cursor => self
                .cursor_provider()
                .ok_or_else(|| anyhow::anyhow!("Cursor provider not available"))?
                .set_service_tier(service_tier),
            _ => Err(anyhow::anyhow!(
                "Service tier switching is only supported for OpenAI models, Cursor models, and Claude Opus 4.8"
            )),
        }
    }

    fn available_service_tiers(&self) -> Vec<&'static str> {
        match self.active_provider() {
            ActiveProvider::Claude => self
                .anthropic_provider()
                .map(|a| a.available_service_tiers())
                .unwrap_or_default(),
            ActiveProvider::OpenAI => self
                .openai_provider()
                .map(|o| o.available_service_tiers())
                .unwrap_or_default(),
            ActiveProvider::Cursor => self
                .cursor_provider()
                .map(|c| c.available_service_tiers())
                .unwrap_or_default(),
            _ => vec![],
        }
    }

    fn native_compaction_mode(&self) -> Option<String> {
        // External runtimes (Cursor ACP) are not in the `ActiveProvider` enum;
        // route compaction capability through the external runtime when it is
        // the effective active provider, so compaction does not fall back to
        // the previously selected provider.
        if self.active_external_provider().is_some() {
            return self
                .cursor_acp_provider()
                .and_then(|p| p.native_compaction_mode());
        }
        match self.active_provider() {
            ActiveProvider::OpenAI => self
                .openai_provider()
                .and_then(|o| o.native_compaction_mode()),
            _ => None,
        }
    }

    fn native_compaction_threshold_tokens(&self) -> Option<usize> {
        if self.active_external_provider().is_some() {
            return self
                .cursor_acp_provider()
                .and_then(|p| p.native_compaction_threshold_tokens());
        }
        match self.active_provider() {
            ActiveProvider::OpenAI => self
                .openai_provider()
                .and_then(|o| o.native_compaction_threshold_tokens()),
            _ => None,
        }
    }

    fn transport(&self) -> Option<String> {
        if self.active_external_provider().is_some() {
            return self.cursor_acp_provider().and_then(|p| p.transport());
        }
        match self.active_provider() {
            ActiveProvider::OpenAI => self.openai_provider().and_then(|o| o.transport()),
            _ => None,
        }
    }

    fn set_transport(&self, transport: &str) -> Result<()> {
        match self.active_provider() {
            ActiveProvider::OpenAI => self
                .openai_provider()
                .ok_or_else(|| anyhow::anyhow!("OpenAI provider not available"))?
                .set_transport(transport),
            _ => Err(anyhow::anyhow!(
                "Transport switching is only supported for OpenAI models"
            )),
        }
    }

    fn available_transports(&self) -> Vec<&'static str> {
        match self.active_provider() {
            ActiveProvider::OpenAI => self
                .openai_provider()
                .map(|o| o.available_transports())
                .unwrap_or_default(),
            ActiveProvider::Gemini => vec![],
            ActiveProvider::Cursor => vec![],
            _ => vec![],
        }
    }

    fn supports_compaction(&self) -> bool {
        if self.active_external_provider().is_some() {
            return self
                .cursor_acp_provider()
                .map(|p| p.supports_compaction())
                .unwrap_or(false);
        }
        match self.active_provider() {
            ActiveProvider::Claude => self.anthropic_provider().is_some(),
            ActiveProvider::OpenAI => self
                .openai_provider()
                .map(|o| o.supports_compaction())
                .unwrap_or(false),
            ActiveProvider::Copilot => self
                .copilot_provider()
                .map(|o| o.supports_compaction())
                .unwrap_or(false),
            ActiveProvider::Antigravity => self
                .antigravity_provider()
                .map(|o| o.supports_compaction())
                .unwrap_or(false),
            ActiveProvider::Gemini => self
                .gemini_provider()
                .map(|o| o.supports_compaction())
                .unwrap_or(false),
            ActiveProvider::Cursor => self
                .cursor_provider()
                .map(|o| o.supports_compaction())
                .unwrap_or(false),
            ActiveProvider::Bedrock => self
                .bedrock_provider()
                .map(|o| o.uses_jcode_compaction())
                .unwrap_or(false),
            ActiveProvider::OpenRouter => self
                .active_openrouter_execution_provider()
                .map(|o| o.supports_compaction())
                .unwrap_or(false),
        }
    }

    fn uses_jcode_compaction(&self) -> bool {
        if self.active_external_provider().is_some() {
            return self
                .cursor_acp_provider()
                .map(|p| p.uses_jcode_compaction())
                .unwrap_or(false);
        }
        match self.active_provider() {
            ActiveProvider::Claude => self.anthropic_provider().is_some(),
            ActiveProvider::OpenAI => self
                .openai_provider()
                .map(|o| o.uses_jcode_compaction())
                .unwrap_or(false),
            ActiveProvider::Copilot => self
                .copilot_provider()
                .map(|o| o.uses_jcode_compaction())
                .unwrap_or(false),
            ActiveProvider::Antigravity => self
                .antigravity_provider()
                .map(|o| o.uses_jcode_compaction())
                .unwrap_or(false),
            ActiveProvider::Gemini => self
                .gemini_provider()
                .map(|o| o.uses_jcode_compaction())
                .unwrap_or(false),
            ActiveProvider::Cursor => self
                .cursor_provider()
                .map(|o| o.uses_jcode_compaction())
                .unwrap_or(false),
            ActiveProvider::Bedrock => false,
            ActiveProvider::OpenRouter => self
                .active_openrouter_execution_provider()
                .map(|o| o.uses_jcode_compaction())
                .unwrap_or(false),
        }
    }

    async fn native_compact(
        &self,
        messages: &[Message],
        existing_summary_text: Option<&str>,
        existing_openai_encrypted_content: Option<&str>,
    ) -> Result<NativeCompactionResult> {
        if self.active_external_provider().is_some() {
            let provider = self.cursor_acp_provider();
            if let Some(cursor_acp) = provider {
                return cursor_acp
                    .native_compact(
                        messages,
                        existing_summary_text,
                        existing_openai_encrypted_content,
                    )
                    .await;
            }
            return Err(anyhow::anyhow!("Cursor ACP provider unavailable"));
        }
        match self.active_provider() {
            ActiveProvider::Claude => {
                if let Some(anthropic) = self.anthropic_provider() {
                    anthropic
                        .native_compact(
                            messages,
                            existing_summary_text,
                            existing_openai_encrypted_content,
                        )
                        .await
                } else {
                    Err(anyhow::anyhow!("Claude provider unavailable"))
                }
            }
            ActiveProvider::OpenAI => {
                if let Some(openai) = self.openai_provider() {
                    openai
                        .native_compact(
                            messages,
                            existing_summary_text,
                            existing_openai_encrypted_content,
                        )
                        .await
                } else {
                    Err(anyhow::anyhow!("OpenAI provider unavailable"))
                }
            }
            ActiveProvider::Copilot => {
                let provider = self.copilot_provider();
                if let Some(copilot) = provider {
                    copilot
                        .native_compact(
                            messages,
                            existing_summary_text,
                            existing_openai_encrypted_content,
                        )
                        .await
                } else {
                    Err(anyhow::anyhow!("Copilot provider unavailable"))
                }
            }
            ActiveProvider::Antigravity => Err(anyhow::anyhow!(
                "Antigravity does not support native compaction"
            )),
            ActiveProvider::Gemini => {
                let provider = self.gemini_provider();
                if let Some(gemini) = provider {
                    gemini
                        .native_compact(
                            messages,
                            existing_summary_text,
                            existing_openai_encrypted_content,
                        )
                        .await
                } else {
                    Err(anyhow::anyhow!("Gemini provider unavailable"))
                }
            }
            ActiveProvider::Cursor => {
                let provider = self.cursor_provider();
                if let Some(cursor) = provider {
                    cursor
                        .native_compact(
                            messages,
                            existing_summary_text,
                            existing_openai_encrypted_content,
                        )
                        .await
                } else {
                    Err(anyhow::anyhow!("Cursor provider unavailable"))
                }
            }
            ActiveProvider::Bedrock => Err(anyhow::anyhow!(
                "AWS Bedrock does not support native compaction"
            )),
            ActiveProvider::OpenRouter => {
                let provider = self.active_openrouter_execution_provider();
                if let Some(openrouter) = provider {
                    openrouter
                        .native_compact(
                            messages,
                            existing_summary_text,
                            existing_openai_encrypted_content,
                        )
                        .await
                } else {
                    Err(anyhow::anyhow!("OpenRouter provider unavailable"))
                }
            }
        }
    }

    fn set_premium_mode(&self, mode: PremiumMode) {
        if let Some(copilot) = self.copilot_provider() {
            copilot.set_premium_mode(mode);
        }
    }

    fn premium_mode(&self) -> PremiumMode {
        if let Some(copilot) = self.copilot_provider() {
            copilot.premium_mode()
        } else {
            PremiumMode::Normal
        }
    }

    fn drain_startup_notices(&self) -> Vec<String> {
        std::mem::take(
            &mut *self
                .startup_notices
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    fn context_window(&self) -> usize {
        if self.active_external_provider().is_some() {
            return self
                .cursor_acp_provider()
                .map(|p| p.context_window())
                .unwrap_or(DEFAULT_CONTEXT_LIMIT);
        }
        match self.active_provider() {
            ActiveProvider::Claude => {
                if let Some(anthropic) = self.anthropic_provider() {
                    anthropic.context_window()
                } else {
                    DEFAULT_CONTEXT_LIMIT
                }
            }
            ActiveProvider::OpenAI => self
                .openai_provider()
                .map(|o| o.context_window())
                .unwrap_or(DEFAULT_CONTEXT_LIMIT),
            ActiveProvider::Copilot => self
                .copilot_provider()
                .map(|o| o.context_window())
                .unwrap_or(DEFAULT_CONTEXT_LIMIT),
            ActiveProvider::Antigravity => self
                .antigravity_provider()
                .map(|o| o.context_window())
                .unwrap_or(DEFAULT_CONTEXT_LIMIT),
            ActiveProvider::Gemini => self
                .gemini_provider()
                .map(|o| o.context_window())
                .unwrap_or(DEFAULT_CONTEXT_LIMIT),
            ActiveProvider::Cursor => self
                .cursor_provider()
                .map(|o| o.context_window())
                .unwrap_or(DEFAULT_CONTEXT_LIMIT),
            ActiveProvider::Bedrock => self
                .bedrock_provider()
                .map(|o| o.context_window())
                .unwrap_or(DEFAULT_CONTEXT_LIMIT),
            ActiveProvider::OpenRouter => self
                .active_openrouter_execution_provider()
                .map(|o| o.context_window())
                .unwrap_or(DEFAULT_CONTEXT_LIMIT),
        }
    }

    fn fork(&self) -> Arc<dyn Provider> {
        let fork_start = std::time::Instant::now();
        let current_model = self.model();
        let active = self.active_provider();

        let mut lap = std::time::Instant::now();
        let mut laps: Vec<(&str, u128)> = Vec::new();
        let mut mark = |name: &'static str, laps: &mut Vec<(&str, u128)>| {
            laps.push((name, lap.elapsed().as_millis()));
            lap = std::time::Instant::now();
        };
        mark("model_active", &mut laps);
        let anthropic = self.anthropic_provider().map(|p| p.fork());
        mark("anthropic", &mut laps);
        let openai = if self.openai_provider().is_some() {
            external::instantiate_expected_external_provider(external::OPENAI_RUNTIME)
        } else {
            None
        };
        mark("openai", &mut laps);
        // Copilot must be forked, not shared: `set_reasoning_effort` (memory
        // sidecar pin) writes a live knob a shared Arc would leak to the main agent.
        let copilot_api = self
            .copilot_api
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .map(fork_shared_model_runtime);
        let antigravity_provider = self
            .antigravity
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let gemini_provider = self
            .gemini
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .map(fork_shared_model_runtime);
        mark("copy", &mut laps);
        let cursor_provider = if self
            .cursor
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
        {
            external::instantiate_expected_external_provider(external::CURSOR_RUNTIME)
        } else {
            None
        };
        mark("cursor", &mut laps);
        let cursor_acp_provider = self
            .cursor_acp
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .map(|p| p.fork());
        let bedrock_provider = if self.bedrock_provider().is_some() {
            Some(Arc::new(new_bedrock_provider()))
        } else {
            None
        };
        mark("bedrock", &mut laps);
        let openrouter = self.openrouter_provider().map(|p| p.fork());
        let (openai_compatible_profiles, active_openai_compatible_profile) =
            ProviderRegistry::new(self).fork_compatible_profiles();

        mark("openrouter", &mut laps);
        let provider = Self {
            anthropic: RwLock::new(anthropic),
            openai: RwLock::new(openai),
            copilot_api: RwLock::new(copilot_api),
            antigravity: RwLock::new(antigravity_provider),
            gemini: RwLock::new(gemini_provider),
            cursor: RwLock::new(cursor_provider),
            cursor_acp: RwLock::new(cursor_acp_provider),
            bedrock: RwLock::new(bedrock_provider),
            openrouter: RwLock::new(openrouter),
            openai_compatible_profiles: RwLock::new(openai_compatible_profiles),
            active_openai_compatible_profile: RwLock::new(active_openai_compatible_profile),
            session_id: RwLock::new(self.bound_session_id()),
            working_dir: RwLock::new(self.bound_working_dir()),
            active: RwLock::new(active),
            active_external: RwLock::new(None),
            startup_notices: RwLock::new(Vec::new()),
            initial_provider: self.initial_provider,
            catalog_scope: self.catalog_scope,
            routes_memo: Mutex::new(None),
            post_auth_refreshes_pending: Arc::clone(&self.post_auth_refreshes_pending),
        };

        provider.bind_instantiated_providers();
        let runtimes_ms = fork_start.elapsed().as_millis();
        let catalog_start = std::time::Instant::now();
        provider.spawn_anthropic_catalog_refresh_if_needed();
        provider.spawn_openai_catalog_refresh_if_needed();
        provider.spawn_cursor_acp_catalog_refresh_if_needed();
        let catalog_ms = catalog_start.elapsed().as_millis();
        let set_model_start = std::time::Instant::now();
        if self.active_external_provider().is_some() {
            // Cursor ACP was active on the template — replicate the selection
            // on the fork instead of going through set_model, which cannot
            // route bare cursor-acp model names.
            if let Some(cursor_acp) = provider.cursor_acp_provider()
                && let Err(err) = cursor_acp.set_model(&current_model)
            {
                crate::logging::warn(&format!(
                    "Failed to preserve Cursor ACP model '{}' for forked session: {err}",
                    current_model
                ));
            }
            provider.set_active_provider_external("cursor-acp");
        } else {
            let switch_request = self.fork_model_switch_request(active, &current_model);
            let _ = provider.set_model(&switch_request);
        }
        crate::logging::info(&format!(
            "[TIMING] provider fork: runtimes={}ms ({}), catalog_spawn={}ms, set_model={}ms, total={}ms",
            runtimes_ms,
            laps.iter()
                .map(|(name, ms)| format!("{name}={ms}"))
                .collect::<Vec<_>>()
                .join(" "),
            catalog_ms,
            set_model_start.elapsed().as_millis(),
            fork_start.elapsed().as_millis()
        ));
        Arc::new(provider)
    }

    fn fork_for_new_session(&self) -> Arc<dyn Provider> {
        // A shared server can outlive config changes made by a model picker in a
        // client process. Ordinary `fork()` intentionally preserves this
        // template's current selection, which is correct for resumed sessions and
        // in-flight helper work but stale for a brand-new session. Reconstruct the
        // orchestrator so the reloadable config cache and current auth state choose
        // the provider/model again.
        let mut provider = Self::new_fast();
        // Reconstruction uses the same composition root. Selection, home,
        // reloadable config and auth/catalog revisions remain part of the key.
        provider.catalog_scope = self.catalog_scope;
        if let Some(working_dir) = self.bound_working_dir() {
            provider.set_working_dir(&working_dir);
        }

        // An explicit CLI initial provider/model remains the starting selection
        // for new sessions, while each session can switch freely afterward.
        if self.initial_provider.is_some() {
            let active = self.active_provider();
            let current_model = self.model();
            let switch_request = self.fork_model_switch_request(active, &current_model);
            if let Err(error) = provider.set_model(&switch_request) {
                crate::logging::warn(&format!(
                    "Failed to preserve initial provider model '{}' for new session: {}",
                    switch_request, error
                ));
            }
        }

        Arc::new(provider)
    }

    fn native_result_sender(&self) -> Option<NativeToolResultSender> {
        match self.active_provider() {
            // Direct API doesn't use native result sender
            ActiveProvider::Claude => None,
            ActiveProvider::OpenAI => None,
            ActiveProvider::Copilot => None,
            ActiveProvider::Antigravity => None,
            ActiveProvider::Gemini => None,
            // Cursor's AgentService keeps its bidirectional stream open until
            // the MCP tool result is sent back over the same stream. Dropping
            // the sender here made every Cursor tool call hang after the tool
            // ran locally.
            ActiveProvider::Cursor => self
                .cursor_provider()
                .and_then(|provider| provider.native_result_sender()),
            ActiveProvider::Bedrock => None,
            ActiveProvider::OpenRouter => None,
        }
    }

    fn switch_active_provider_to(&self, provider: &str) -> Result<()> {
        let target = Self::parse_provider_hint(provider)
            .ok_or_else(|| anyhow::anyhow!("Unknown provider `{}`", provider))?;
        if !self.provider_is_configured(target) {
            anyhow::bail!(
                "Provider `{}` is not configured in this session",
                Self::provider_key(target)
            );
        }
        self.set_active_provider(target);
        self.auto_select_multi_account_for_provider(target);
        Ok(())
    }
}

mod cache_retention;
pub use cache_retention::{
    cache_ttl_for_provider, cache_ttl_for_provider_model, cache_ttl_is_estimate,
};

#[cfg(test)]
mod tests;

#[cfg(test)]
mod bedrock_placeholder_default_tests {
    use super::*;

    fn route(model: &str, available: bool) -> ModelRoute {
        ModelRoute {
            model: model.to_string(),
            provider: "AWS Bedrock".to_string(),
            api_method: "bedrock".to_string(),
            available,
            detail: String::new(),
            usage: None,
            cheapness: None,
        }
    }

    /// The newest usable Claude in the catalog wins.
    #[test]
    fn bedrock_placeholder_promotes_to_newest_usable_claude() {
        let routes = vec![
            route(bedrock::BedrockProvider::PLACEHOLDER_DEFAULT_MODEL, true),
            route("anthropic.claude-opus-6-20270101-v1:0", true),
            route("anthropic.claude-sonnet-4-20250514-v1:0", true),
            route("amazon.nova-pro-v1:0", true),
        ];
        assert_eq!(
            bedrock_promoted_default(bedrock::BedrockProvider::PLACEHOLDER_DEFAULT_MODEL, &routes)
                .as_deref(),
            Some("anthropic.claude-opus-6-20270101-v1:0")
        );
    }

    /// The placeholder is the shipped flagship; only-older catalogs never demote it.
    #[test]
    fn bedrock_placeholder_never_demotes_to_older_catalog_release() {
        let routes = vec![
            route(bedrock::BedrockProvider::PLACEHOLDER_DEFAULT_MODEL, true),
            route("anthropic.claude-sonnet-4-20250514-v1:0", true),
            route("us.anthropic.claude-opus-4-6-v1", true),
            route("amazon.nova-pro-v1:0", true),
        ];
        assert_eq!(
            bedrock_promoted_default(bedrock::BedrockProvider::PLACEHOLDER_DEFAULT_MODEL, &routes),
            None
        );
    }

    /// Newer-but-unusable routes are skipped, next newest wins.
    #[test]
    fn bedrock_placeholder_skips_unusable_routes() {
        // A newer Opus needing a missing profile is unusable and skipped.
        let routes = vec![
            route("anthropic.claude-opus-6-20270101-v1:0", false),
            route("anthropic.claude-opus-5-6-20260101-v1:0", true),
        ];
        assert_eq!(
            bedrock_promoted_default(bedrock::BedrockProvider::PLACEHOLDER_DEFAULT_MODEL, &routes)
                .as_deref(),
            Some("anthropic.claude-opus-5-6-20260101-v1:0")
        );
    }

    /// End to end: a cached catalog promotes a strictly newer Claude release,
    /// never an older one; no catalog or only-older keeps the shipped flagship.
    #[test]
    fn new_bedrock_provider_starts_on_newest_cached_flagship() {
        let _guard = crate::storage::lock_test_env();
        let temp = tempfile::tempdir().expect("tempdir");
        let keys = [
            "JCODE_HOME",
            "JCODE_BEDROCK_MODEL",
            "JCODE_BEDROCK_REGION",
            "AWS_REGION",
            "AWS_DEFAULT_REGION",
        ];
        let saved: Vec<_> = keys.iter().map(|k| (*k, jcode_env::var_os(k))).collect();
        for key in &keys[1..] {
            crate::env::remove_var(key);
        }
        crate::env::set_var("JCODE_HOME", temp.path());

        let fresh = new_bedrock_provider();
        assert_eq!(
            fresh.model(),
            bedrock::BedrockProvider::PLACEHOLDER_DEFAULT_MODEL,
            "no catalog: keep the shipped flagship rather than guess from the known list"
        );

        let cache = crate::storage::app_config_dir()
            .expect("config dir")
            .join("bedrock_models_cache.json");
        std::fs::create_dir_all(cache.parent().unwrap()).unwrap();

        std::fs::write(
            &cache,
            serde_json::json!({
                "models": ["anthropic.claude-3-5-sonnet-20241022-v2:0", "amazon.nova-pro-v1:0"],
                "inference_profiles": [],
                "region": null,
                "fetched_at_rfc3339": "2026-10-01T00:00:00Z",
            })
            .to_string(),
        )
        .unwrap();
        let older_only = new_bedrock_provider().model();

        std::fs::write(
            &cache,
            serde_json::json!({
                "models": [
                    "anthropic.claude-3-5-sonnet-20241022-v2:0",
                    "anthropic.claude-sonnet-4-20250514-v1:0",
                    "anthropic.claude-opus-6-v1:0",
                ],
                "inference_profiles": [],
                "region": null,
                "fetched_at_rfc3339": "2026-10-01T00:00:00Z",
            })
            .to_string(),
        )
        .unwrap();
        let upgraded = new_bedrock_provider().model();

        std::fs::write(
            &cache,
            serde_json::json!({
                "models": [
                    "anthropic.claude-3-5-sonnet-20241022-v2:0",
                    "anthropic.claude-opus-6-20270101-v1:0",
                ],
                "inference_profiles": [],
                "region": null,
                "fetched_at_rfc3339": "2026-10-01T00:00:00Z",
            })
            .to_string(),
        )
        .unwrap();
        let promoted = new_bedrock_provider().model();

        crate::env::set_var(
            "JCODE_BEDROCK_MODEL",
            "anthropic.claude-3-5-haiku-20241022-v1:0",
        );
        let pinned = new_bedrock_provider().model();

        for (key, value) in saved {
            match value {
                Some(value) => crate::env::set_var(key, value),
                None => crate::env::remove_var(key),
            }
        }
        assert_eq!(
            older_only,
            bedrock::BedrockProvider::PLACEHOLDER_DEFAULT_MODEL,
            "only-older catalog must not demote the shipped flagship"
        );
        assert_eq!(
            upgraded, "anthropic.claude-opus-6-v1:0",
            "catalog flagship strictly newer than the shipped default promotes"
        );
        assert_eq!(
            promoted, "anthropic.claude-opus-6-20270101-v1:0",
            "a newer catalog release still upgrades the default"
        );
        assert_eq!(pinned, "anthropic.claude-3-5-haiku-20241022-v1:0");
    }

    #[test]
    fn bedrock_explicit_model_is_never_replaced() {
        let routes = vec![route("us.anthropic.claude-opus-6-v1", true)];
        assert_eq!(
            bedrock_promoted_default("anthropic.claude-sonnet-4-20250514-v1:0", &routes),
            None
        );
    }
}
