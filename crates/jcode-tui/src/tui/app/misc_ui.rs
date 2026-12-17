use super::*;

/// Resolved per-million-token pricing for the active model, used to turn a
/// single API call's token usage into a dollar cost. Shared by the local
/// (`preview_local_usage`) and remote (`reprice_remote_call`) billing paths so
/// they cannot drift apart.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ResolvedTokenPricing {
    /// Fresh (uncached) input price in $/1M tokens.
    pub prompt_price: f32,
    /// Output/completion price in $/1M tokens.
    pub completion_price: f32,
    /// Cache-read price in $/1M tokens when known; falls back to `prompt_price`.
    pub cache_read_price: Option<f32>,
    /// Whether the active model is Anthropic/Claude (drives split-accounting and
    /// the cache-write premium).
    pub is_anthropic: bool,
    /// OpenAI reports both reads and writes as subsets of input_tokens.
    pub is_openai: bool,
}

impl ResolvedTokenPricing {
    fn cost_for_report(self, usage: &jcode_provider_core::SimpleCompletionUsage) -> f32 {
        self.cost_for_usage(
            usage.input_tokens.unwrap_or(0),
            usage.output_tokens.unwrap_or(0),
            usage.cache_read_input_tokens.unwrap_or(0),
            usage.cache_creation_input_tokens.unwrap_or(0),
        )
    }

    /// Dollar cost of one API call's reported usage.
    ///
    /// Providers report usage with two different conventions:
    ///   - Split accounting (Anthropic): `input_tokens` already EXCLUDES the
    ///     cache-read and cache-creation counts, which are reported separately.
    ///     Subtracting cache-read from input again would double count it and bill
    ///     fresh input at ~$0 on cache-hit turns.
    ///   - Subset accounting (OpenAI-style): cached tokens are counted INSIDE
    ///     `input_tokens`, so subtract both reads and writes before pricing each
    ///     category once. Modern OpenAI cache writes use a 1.25x input rate.
    pub fn cost_for_usage(
        &self,
        input_tokens: u64,
        output_tokens: u64,
        cache_read_tokens: u64,
        cache_creation_tokens: u64,
    ) -> f32 {
        let split_accounting = self.is_anthropic
            || (!self.is_openai && (cache_creation_tokens > 0 || cache_read_tokens > input_tokens));

        let fresh_input_tokens = if split_accounting {
            input_tokens
        } else {
            input_tokens
                .saturating_sub(cache_read_tokens)
                .saturating_sub(cache_creation_tokens)
        };

        let prompt_cost = (fresh_input_tokens as f32 * self.prompt_price) / 1_000_000.0;
        let completion_cost = (output_tokens as f32 * self.completion_price) / 1_000_000.0;
        // Cache-read tokens are billed at the (cheaper) cache-read rate when we
        // know it; otherwise treat them as regular input tokens.
        let cache_read_cost = match self.cache_read_price {
            Some(price) => (cache_read_tokens as f32 * price) / 1_000_000.0,
            None => (cache_read_tokens as f32 * self.prompt_price) / 1_000_000.0,
        };
        // Write pricing replaces ordinary input pricing, it is not an extra
        // charge on top of already-billed OpenAI input tokens.
        let cache_write_cost = if cache_creation_tokens > 0 {
            let multiplier = if self.is_anthropic {
                if crate::provider::anthropic::is_cache_ttl_1h() {
                    2.0
                } else {
                    1.25
                }
            } else if self.is_openai {
                1.25
            } else {
                1.0
            };
            (cache_creation_tokens as f32 * self.prompt_price * multiplier) / 1_000_000.0
        } else {
            0.0
        };

        prompt_cost + completion_cost + cache_read_cost + cache_write_cost
    }
}

/// Usage is cumulative within an attempt. A missing counter (including a wire
/// zero) must not rewind progress. Reject older snapshots before they can
/// overwrite the cache classification or wipe a newer output preview.
pub(super) fn observe_call_usage(
    usage: &mut jcode_provider_core::SimpleCompletionUsage,
    input: Option<u64>,
    output: Option<u64>,
    read: Option<u64>,
    write: Option<u64>,
) -> bool {
    if input.unwrap_or(0) == 0 && output.unwrap_or(0) == 0 && read.is_none() && write.is_none() {
        return false;
    }
    let old_input = usage.input_tokens.unwrap_or(0);
    let old_output = usage.output_tokens.unwrap_or(0);
    let regressed = |n: Option<u64>, old| n.is_some_and(|n| n != 0 && n < old);
    if input.unwrap_or(0) <= old_input
        && output.unwrap_or(0) <= old_output
        && (regressed(input, old_input) || regressed(output, old_output))
    {
        return false;
    }
    usage.observe(
        input.map(|n| n.max(old_input)),
        output.map(|n| n.max(old_output)),
        read,
        write,
    );
    true
}

impl CostState {
    fn record_spend(&mut self, key: String, amount: f32) {
        if !amount.is_finite() || amount <= 0.0 {
            return;
        }
        // Keep disk I/O off the render path, including on tool continuations.
        self.spend_writes.retain(|write| !write.is_finished());
        self.spend_writes.push(std::thread::spawn(move || {
            crate::provider_activity::record_spend(&key, f64::from(amount));
        }));
    }

    /// The ledger accepts positive charges only. Commit the latest reported
    /// price once, never an intermediate price or an unreported byte estimate.
    pub(super) fn settle_remote_call(&mut self) {
        self.remote_call.closed = true;
        if let Some(key) = self.remote_call.spend_key.take() {
            self.record_spend(key, self.remote_call.amount);
        }
    }
}

impl Drop for CostState {
    fn drop(&mut self) {
        // /quit, terminal errors and session switches may have no Done event.
        for write in self.spend_writes.drain(..) {
            if write.join().is_err() {
                crate::logging::warn("API spend writer stopped unexpectedly");
            }
        }
        if let Some(key) = self.remote_call.spend_key.take() {
            crate::provider_activity::record_spend(&key, f64::from(self.remote_call.amount));
        }
    }
}

fn remote_provider_is_inherently_billed(provider_name: &str) -> bool {
    provider_name.contains("opencode")
        || provider_name.contains("openrouter")
        || provider_name.contains("bedrock")
        || provider_name.contains("cerebras")
        || provider_name.contains("compatible")
        || crate::provider_catalog::openai_compatible_profile_id_for_display_name(provider_name)
            .and_then(crate::provider_catalog::openai_compatible_profile_by_id)
            .is_some_and(|profile| profile.requires_api_key)
}

/// Update cost calculation based on token usage (for API-key providers)
impl App {
    pub(super) fn current_streaming_tps_elapsed(&self) -> Duration {
        let mut elapsed = self.streaming.streaming_tps_elapsed;
        if let Some(start) = self.streaming.streaming_tps_start {
            elapsed += start.elapsed();
        }
        elapsed
    }

    pub(super) fn snapshot_streaming_tps(&mut self) {
        self.streaming.streaming_tps_observed_output_tokens =
            self.streaming.streaming_total_output_tokens;
        self.streaming.streaming_tps_observed_elapsed = self.current_streaming_tps_elapsed();
    }

    pub(super) fn resume_streaming_tps(&mut self) {
        self.streaming.streaming_tps_collect_output = true;
        if self.streaming.streaming_tps_start.is_none() {
            self.streaming.streaming_tps_start = Some(Instant::now());
        }
    }

    pub(super) fn pause_streaming_tps(&mut self, keep_collecting_output: bool) {
        if let Some(start) = self.streaming.streaming_tps_start.take() {
            self.streaming.streaming_tps_elapsed += start.elapsed();
        }
        self.streaming.streaming_tps_collect_output = keep_collecting_output;
    }

    pub(super) fn reset_streaming_tps(&mut self) {
        self.streaming.response_output.reset();
        self.streaming.streaming_tps_start = None;
        self.streaming.streaming_tps_elapsed = Duration::ZERO;
        self.streaming.streaming_tps_collect_output = false;
        self.streaming.streaming_total_output_tokens = 0;
        self.streaming.streaming_tps_observed_output_tokens = 0;
        self.streaming.streaming_tps_observed_elapsed = Duration::ZERO;
    }

    pub(super) fn open_usage_inline_loading(&mut self) {
        self.push_usage_loading_card();
        self.inline_interactive_state = None;
        self.inline_view_state = None;
        self.input.clear();
        self.cursor_pos = 0;
        self.set_status_notice("Usage → refreshing");
    }

    pub(super) fn request_usage_report(&mut self) {
        use crate::bus::{Bus, BusEvent};

        if self.usage_report_refreshing {
            return;
        }
        self.usage_report_refreshing = true;

        let publish = || async move {
            let results = crate::usage::fetch_all_provider_usage_progressive(|progress| {
                Bus::global().publish(BusEvent::UsageReportProgress(progress));
            })
            .await;
            Bus::global().publish(BusEvent::UsageReport(results));
        };

        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::spawn(publish());
        } else {
            std::thread::spawn(move || {
                if let Ok(runtime) = tokio::runtime::Runtime::new() {
                    runtime.block_on(publish());
                }
            });
        }
    }

    pub(super) fn update_cost_impl(&mut self) {
        let Some(pricing) = self.resolve_local_cost_pricing() else {
            return;
        };
        self.accrue_api_cost(self.current_usage_cost(pricing));
    }

    fn accrue_api_cost(&mut self, call_cost: f32) {
        self.cost.total_cost += call_cost;
        // The hosted relay includes estimated output and a combined prompt
        // count. Show it live, but never persist it as a local API charge.
        if let Some(key) = self.api_key_spend_key() {
            self.cost.record_spend(key, call_cost);
        }
    }

    fn resolve_local_cost_pricing(&mut self) -> Option<ResolvedTokenPricing> {
        if self.is_serverless_session() {
            return self.hosted_api_key_pricing();
        }
        let provider_name = self.provider.name().to_lowercase();
        let runtime_provider = active_runtime_provider_key();
        let auth_status = crate::auth::AuthStatus::check_fast();

        let pinned_anthropic = jcode_provider_core::pinned_mode_for(
            jcode_provider_core::DualAuthProvider::Anthropic,
            runtime_provider.as_deref(),
        );
        let pinned_openai = jcode_provider_core::pinned_mode_for(
            jcode_provider_core::DualAuthProvider::OpenAI,
            runtime_provider.as_deref(),
        );
        let is_explicit_anthropic_api = matches!(
            pinned_anthropic,
            Some(jcode_provider_core::AuthMode::ApiKey)
        );
        let is_explicit_anthropic_oauth =
            matches!(pinned_anthropic, Some(jcode_provider_core::AuthMode::Oauth));
        let is_explicit_openai_api =
            matches!(pinned_openai, Some(jcode_provider_core::AuthMode::ApiKey));
        let is_explicit_openai_oauth =
            matches!(pinned_openai, Some(jcode_provider_core::AuthMode::Oauth));

        let is_anthropic = provider_name.contains("anthropic") || provider_name.contains("claude");
        let is_openai = provider_name.contains("openai");

        // Whether the user is billed per token for this turn (direct API key).
        let billed_per_token = if provider_name.contains("openrouter") {
            crate::provider::openrouter::OpenRouterTransportState::from_current_env(
                runtime_provider.as_deref(),
            )
            .accrues_user_api_key_cost()
        } else if is_anthropic {
            // Anthropic Auto prefers OAuth (Claude subscription, no per-token
            // user cost) when OAuth credentials exist, so only accrue API-key
            // cost when the API key is the credential that will actually be used.
            is_explicit_anthropic_api
                || (!is_explicit_anthropic_oauth
                    && auth_status.anthropic.has_api_key
                    && !auth_status.anthropic.has_oauth)
        } else if is_openai {
            is_explicit_openai_api
                || (!is_explicit_openai_oauth
                    && auth_status.openai_has_api_key
                    && !auth_status.openai_has_oauth)
        } else {
            provider_name.contains("bedrock")
                || provider_name.contains("azure-openai")
                || crate::provider_catalog::openai_compatible_profile_by_id(provider_name.trim())
                    .is_some_and(|profile| profile.requires_api_key)
        };

        if !billed_per_token {
            return None;
        }

        Some(self.token_pricing(&self.provider.model(), is_anthropic, is_openai))
    }

    /// Some providers only report usage at the end of the response. Count
    /// generated bytes as they arrive, independently of rendering/compaction.
    /// Resolve the rate once, not per delta or on the frame path.
    pub(super) fn note_output_for_cost(&mut self, delta: &str) {
        if delta.is_empty() || self.is_replay {
            return;
        }
        if self.streaming.response_output.unreported_bytes == 0 {
            self.refresh_output_price();
        }
        self.streaming.response_output.unreported_bytes += delta.len();
    }

    pub(super) fn refresh_output_price(&mut self) {
        let pricing = if self.is_remote {
            self.resolve_remote_cost_pricing()
        } else {
            self.resolve_local_cost_pricing()
        };
        self.streaming.response_output.output_price = pricing.map(|p| p.completion_price);
    }

    pub(super) fn preview_local_usage(
        &mut self,
        usage: &jcode_provider_core::SimpleCompletionUsage,
    ) {
        self.streaming.response_output.pending_cost = self
            .resolve_local_cost_pricing()
            .map_or(0.0, |p| p.cost_for_report(usage));
    }

    /// Settle the same cumulative snapshot handed to telemetry. A turn may
    /// include several calls, or none with usage. Never reuse context counters
    /// from the previous request when a stream closes without a report.
    pub(super) fn settle_local_call(&mut self, usage: &jcode_provider_core::SimpleCompletionUsage) {
        let output = &mut self.streaming.response_output;
        output.unreported_bytes = 0;
        let cost = std::mem::take(&mut output.pending_cost);
        self.token_accounting.total_input_tokens += usage.input_tokens.unwrap_or(0);
        self.token_accounting.total_output_tokens += usage.output_tokens.unwrap_or(0);
        if cost > 0.0 {
            self.accrue_api_cost(cost);
        }
    }

    fn current_usage_cost(&self, pricing: ResolvedTokenPricing) -> f32 {
        pricing.cost_for_usage(
            self.streaming.streaming_input_tokens,
            self.streaming.streaming_output_tokens,
            self.streaming.streaming_cache_read_tokens.unwrap_or(0),
            self.streaming.streaming_cache_creation_tokens.unwrap_or(0),
        )
    }

    /// Reprice the whole call. On OpenAI a late cache read *replaces* fresh
    /// input, so the price can fall even while output is growing.
    pub(super) fn reprice_remote_call(&mut self) {
        let Some(pricing) = self.resolve_remote_cost_pricing() else {
            return;
        };
        let amount = pricing.cost_for_report(&self.cost.remote_call.usage);
        if !amount.is_finite() {
            return;
        }
        if self.cost.remote_call.prior_total.is_none() {
            self.cost.remote_call.spend_key = self.api_key_spend_key();
        }
        let call = &mut self.cost.remote_call;
        let prior = *call.prior_total.get_or_insert(self.cost.total_cost);
        self.cost.total_cost = prior + amount;
        call.amount = amount;
    }

    /// Seed `cost.total_cost` from token totals restored when resuming a
    /// session, so the cost widget reflects prior spend instead of showing `$0`
    /// until a new call happens.
    ///
    /// The live path (`reprice_remote_call`) only ever observes per-call
    /// usage events for calls that happen *during* this client's lifetime. When
    /// an older session is reopened, its historical token totals are restored
    /// from the server but the dollar cost was never reconstructed, leaving the
    /// widget stuck at `$0`. This prices the restored totals once, the same way
    /// a single completed call is priced, and overwrites `total_cost` (rather
    /// than accruing) so it is idempotent across repeated history snapshots.
    pub(super) fn seed_cost_from_history_totals(
        &mut self,
        totals: &crate::protocol::TokenUsageTotals,
    ) {
        if totals.input_tokens == 0 && totals.output_tokens == 0 {
            return;
        }
        let Some(pricing) = self.resolve_remote_cost_pricing() else {
            return;
        };
        let cost = pricing.cost_for_usage(
            totals.input_tokens,
            totals.output_tokens,
            totals.cache_read_input_tokens,
            totals.cache_creation_input_tokens,
        );
        if cost.is_finite() {
            self.cost.total_cost = cost;
        }
    }

    /// Capture the source at pricing time, not after a possible route switch.
    fn api_key_spend_key(&self) -> Option<String> {
        if self.is_replay || self.is_serverless_session() {
            return None;
        }
        use crate::tui::TuiState;
        let label = <Self as TuiState>::provider_name(self);
        let runtime = active_runtime_provider_key();
        Some(crate::provider_activity::source_key_for_provider_label(
            &label,
            runtime.as_deref(),
        ))
    }

    /// Resolve per-token pricing for the active *remote* session, or `None` when
    /// the session is not billed per token (e.g. an OAuth subscription, or a
    /// provider we cannot price). Mirrors the cost-based decision the info widget
    /// uses so the displayed `$` total and the widget stay consistent.
    fn resolve_remote_cost_pricing(&mut self) -> Option<ResolvedTokenPricing> {
        use crate::tui::TuiState;
        if !self.is_remote {
            return None;
        }
        if self.is_serverless_session() {
            return self.hosted_api_key_pricing();
        }

        let model = <Self as TuiState>::provider_model(self);
        let provider_name = <Self as TuiState>::provider_name(self).to_lowercase();
        let is_anthropic = provider_name.contains("anthropic") || provider_name.contains("claude");
        let is_openai = provider_name.contains("openai");

        // The server resolves the active credential authoritatively; only bill
        // when it is an API key (OAuth subscriptions are not metered per token).
        let api_key_billed = matches!(
            self.remote_resolved_credential,
            Some(jcode_provider_core::ResolvedCredential::ApiKey)
        );

        // For dual-auth providers (Anthropic/OpenAI) we require an API-key
        // credential. Other cost-based providers (OpenCode, OpenRouter direct,
        // bedrock-style API-key profiles) always meter per token when remote.
        let billed = if is_anthropic || is_openai {
            api_key_billed
        } else {
            // Providers that are inherently cost-based when proxied remotely.
            remote_provider_is_inherently_billed(&provider_name)
        };
        if !billed {
            return None;
        }

        Some(self.token_pricing(&model, is_anthropic, is_openai))
    }

    /// `serverless` is a transport, not a pricing source. Use the same
    /// confirmed credential and provider family as the usage widget, never
    /// the client's login or a requested account that may have failed over.
    fn hosted_api_key_pricing(&mut self) -> Option<ResolvedTokenPricing> {
        let credential = if self.is_remote {
            if self.remote_session_facts_provisional {
                return None;
            }
            self.remote_resolved_credential
        } else {
            self.provider.active_resolved_credential()
        };
        if credential != Some(jcode_provider_core::ResolvedCredential::ApiKey) {
            return None;
        }
        let model = self
            .serving_route
            .as_ref()
            .map(|r| r.model.clone())
            .or_else(|| {
                if self.is_remote {
                    self.remote_provider_model.clone()
                } else {
                    Some(self.provider.model())
                }
            })?;
        let family = self.hosted_family(Some(&model))?;
        Some(self.token_pricing(&model, family == "claude", family == "openai"))
    }

    fn token_pricing(
        &mut self,
        model: &str,
        is_anthropic: bool,
        is_openai: bool,
    ) -> ResolvedTokenPricing {
        self.refresh_cached_pricing(model, is_anthropic, is_openai);
        ResolvedTokenPricing {
            prompt_price: *self.cost.cached_prompt_price.get_or_insert(15.0),
            completion_price: *self.cost.cached_completion_price.get_or_insert(60.0),
            cache_read_price: self.cost.cached_cache_read_price,
            is_anthropic,
            is_openai,
        }
    }

    /// Display-only API-rate equivalent, independent of the payment method.
    pub(super) fn response_api_value(&mut self) -> Option<f32> {
        use crate::tui::TuiState;
        let model = <Self as TuiState>::provider_model(self);
        let name = <Self as TuiState>::provider_name(self).to_lowercase();
        let is_anthropic = name.contains("anthropic") || name.contains("claude");
        let is_openai = name.contains("openai");
        self.refresh_cached_pricing(&model, is_anthropic, is_openai);
        self.cost.cached_price_model.as_ref()?;
        let pricing = ResolvedTokenPricing {
            prompt_price: self.cost.cached_prompt_price?,
            completion_price: self.cost.cached_completion_price?,
            cache_read_price: self.cost.cached_cache_read_price,
            is_anthropic,
            is_openai,
        };
        Some(self.current_usage_cost(pricing))
    }

    /// Resolve and cache per-model pricing for the active provider. Uses the
    /// unified resolver (curated static tables, then the OpenRouter caches,
    /// then the live models.dev catalog) so any metered provider gets real
    /// per-model prices instead of the generic defaults. Honors the active
    /// service tier (`/fast on` priority, OpenAI flex), which changes
    /// per-token rates on premium models. Re-resolves when the model or tier
    /// changes.
    fn refresh_cached_pricing(&mut self, model: &str, is_anthropic: bool, is_openai: bool) {
        let service_tier = self.active_service_tier_for_pricing();
        let source_key = if is_anthropic {
            "claude:api-key".to_string()
        } else if is_openai {
            "openai:api-key".to_string()
        } else {
            use crate::tui::TuiState;
            let label = <Self as TuiState>::provider_name(self);
            let runtime = active_runtime_provider_key();
            crate::provider_activity::source_key_for_provider_label(&label, runtime.as_deref())
        };
        // The same model id can be served by different transports and tiers.
        let price_key = format!(
            "{source_key}|{model}|{}",
            service_tier.as_deref().unwrap_or("")
        );
        if self.cost.cached_price_model.as_deref() == Some(price_key.as_str()) {
            return;
        }
        let per_mtok = |micros: Option<u64>| micros.map(|m| m as f32 / 1_000_000.0);
        let estimate = crate::provider::pricing::metered_pricing_for_source_with_tier(
            &source_key,
            model,
            service_tier.as_deref(),
        );

        if let Some(estimate) = estimate {
            self.cost.cached_prompt_price = per_mtok(estimate.input_price_per_mtok_micros);
            self.cost.cached_completion_price = per_mtok(estimate.output_price_per_mtok_micros);
            self.cost.cached_cache_read_price = per_mtok(estimate.cache_read_price_per_mtok_micros);
            self.cost.cached_price_model = Some(price_key);
            return;
        }

        // Unknown model/provider: clear any prices cached for a previous model
        // so the generic defaults apply instead of another model's rates, and
        // do NOT memoize the miss. The models.dev catalog refreshes in the
        // background, so a later call can succeed (e.g. first run with an empty
        // pricing cache); the retry is a cheap in-memory lookup per API call.
        if self.cost.cached_price_model.is_some() {
            self.cost.cached_prompt_price = None;
            self.cost.cached_completion_price = None;
            self.cost.cached_cache_read_price = None;
            self.cost.cached_price_model = None;
        }
    }

    /// Active service tier for pricing purposes: the server-reported tier for
    /// remote sessions, the local provider's tier otherwise. `None` means the
    /// standard tier.
    fn active_service_tier_for_pricing(&self) -> Option<String> {
        if self.is_remote {
            self.remote_service_tier
                .as_deref()
                .map(str::trim)
                .filter(|tier| !tier.is_empty())
                .map(str::to_string)
        } else {
            self.provider.service_tier()
        }
    }

    pub(super) fn compute_streaming_tps(&self) -> Option<f32> {
        if !crate::config::config().display.show_tps {
            return None;
        }
        let elapsed_secs = self.streaming.streaming_tps_observed_elapsed.as_secs_f32();
        let total_tokens = self.streaming.streaming_tps_observed_output_tokens;
        if elapsed_secs > 0.1 && total_tokens > 0 {
            Some(total_tokens as f32 / elapsed_secs)
        } else {
            None
        }
    }

    pub(super) fn handle_changelog_key(&mut self, code: KeyCode) -> Result<()> {
        let scroll = self.changelog_scroll.unwrap_or(0);
        match code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.changelog_scroll = None;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.changelog_scroll = Some(scroll.saturating_add(1));
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.changelog_scroll = Some(scroll.saturating_sub(1));
            }
            KeyCode::PageDown | KeyCode::Char(' ') => {
                self.changelog_scroll = Some(scroll.saturating_add(20));
            }
            KeyCode::PageUp => {
                self.changelog_scroll = Some(scroll.saturating_sub(20));
            }
            KeyCode::Home | KeyCode::Char('g') => {
                self.changelog_scroll = Some(0);
            }
            KeyCode::End | KeyCode::Char('G') => {
                self.changelog_scroll = Some(usize::MAX);
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn handle_help_key(&mut self, code: KeyCode) -> Result<()> {
        let scroll = self.help_scroll.unwrap_or(0);
        match code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.help_scroll = None;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.help_scroll = Some(scroll.saturating_add(1));
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.help_scroll = Some(scroll.saturating_sub(1));
            }
            KeyCode::PageDown | KeyCode::Char(' ') => {
                self.help_scroll = Some(scroll.saturating_add(20));
            }
            KeyCode::PageUp => {
                self.help_scroll = Some(scroll.saturating_sub(20));
            }
            KeyCode::Home | KeyCode::Char('g') => {
                self.help_scroll = Some(0);
            }
            KeyCode::End | KeyCode::Char('G') => {
                self.help_scroll = Some(usize::MAX);
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn handle_model_status_key(&mut self, code: KeyCode) -> Result<()> {
        let scroll = self.model_status_scroll.unwrap_or(0);
        match code {
            KeyCode::Esc | KeyCode::Char('q') => {
                self.model_status_scroll = None;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.model_status_scroll = Some(scroll.saturating_add(1));
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.model_status_scroll = Some(scroll.saturating_sub(1));
            }
            KeyCode::PageDown | KeyCode::Char(' ') => {
                self.model_status_scroll = Some(scroll.saturating_add(20));
            }
            KeyCode::PageUp => {
                self.model_status_scroll = Some(scroll.saturating_sub(20));
            }
            KeyCode::Home | KeyCode::Char('g') => {
                self.model_status_scroll = Some(0);
            }
            KeyCode::End | KeyCode::Char('G') => {
                self.model_status_scroll = Some(usize::MAX);
            }
            KeyCode::Char('c') => {
                let success = super::helpers::copy_to_clipboard(&self.model_status_content);
                if success {
                    self.set_status_notice("Copied provider test coverage report".to_string());
                } else {
                    self.set_status_notice(
                        "Failed to copy provider test coverage report".to_string(),
                    );
                }
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::remote_provider_is_inherently_billed;

    #[test]
    fn remote_billing_recognizes_deepseek_display_name() {
        assert!(remote_provider_is_inherently_billed("DeepSeek"));
    }

    #[test]
    fn remote_billing_does_not_meter_no_auth_compatible_profiles() {
        for provider_name in ["LM Studio", "Ollama"] {
            assert!(
                !remote_provider_is_inherently_billed(provider_name),
                "{provider_name} should not be billed per token"
            );
        }
    }
}

#[cfg(test)]
mod cache_cost_tests {
    use super::ResolvedTokenPricing;

    #[test]
    fn openai_cache_writes_replace_uncached_input_cost() {
        let pricing = ResolvedTokenPricing {
            prompt_price: 10.0,
            completion_price: 40.0,
            cache_read_price: Some(1.0),
            is_anthropic: false,
            is_openai: true,
        };
        // 10K total = 2K ordinary + 6K cache reads + 2K cache writes.
        let cost = pricing.cost_for_usage(10_000, 100, 6_000, 2_000);
        let expected = (2_000.0 * 10.0 + 6_000.0 + 2_000.0 * 12.5 + 100.0 * 40.0) / 1_000_000.0;
        assert!((cost - expected).abs() < 0.000001, "{cost} != {expected}");
        assert!((pricing.cost_for_usage(10_000, 0, 6_000, 0) - 0.046).abs() < 0.000001);
    }
}
