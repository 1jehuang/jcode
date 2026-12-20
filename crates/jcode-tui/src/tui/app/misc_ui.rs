use super::*;

use crate::protocol::UsagePricingStatus;
use crate::provider::pricing::UsagePricing;

fn report_cost(
    pricing: UsagePricing,
    usage: &jcode_provider_core::SimpleCompletionUsage,
    ttls: Option<crate::message::CacheWriteTtls>,
) -> Option<f64> {
    pricing.cost_for_report(
        usage.input_tokens.unwrap_or(0),
        usage.output_tokens.unwrap_or(0),
        usage.cache_read_input_tokens.unwrap_or(0),
        usage.cache_creation_input_tokens.unwrap_or(0),
        ttls,
    )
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
    if input.is_none() && output.is_none() && read.is_none() && write.is_none() {
        return false;
    }
    usage.observe_cumulative(input, output, read, write)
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
        self.cost.remote_call.tps_timed = true;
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
        self.cost.remote_call.tps_base = None;
        self.cost.remote_call.tps_timed = false;
        self.cost.remote_call.tps_overflow = false;
        self.streaming.response_output.reset();
        self.streaming.streaming_tps_start = None;
        self.streaming.streaming_tps_elapsed = Duration::ZERO;
        self.streaming.streaming_tps_collect_output = false;
        self.streaming.streaming_tps_incomplete = false;
        self.streaming.streaming_total_output_tokens = 0;
        self.streaming.streaming_tps_observed_output_tokens = 0;
        self.streaming.streaming_tps_observed_elapsed = Duration::ZERO;
    }

    pub(super) fn open_usage_inline_loading(&mut self) {
        self.usage_reset.display_source_key = None;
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
        let Some((source, model)) = self.metered_route() else {
            return;
        };
        let amount = self
            .token_pricing(&source, &model)
            .and_then(|p| self.current_usage_cost(p));
        self.accrue_api_cost(amount);
    }

    fn accrue_api_cost(&mut self, amount: Option<f64>) {
        self.cost.incomplete |= amount.is_none();
        self.cost.priced |= amount.is_some();
        self.cost.total_cost += amount.unwrap_or(0.0);
    }

    fn local_route_is_metered(&self, source: &str) -> bool {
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

        let is_anthropic = source == "claude:api-key";
        let is_openai = source == "openai:api-key";

        // Whether the user is billed per token for this turn (direct API key).
        if (is_anthropic || is_openai)
            && let Some(credential) = self.provider.active_resolved_credential()
        {
            return credential == jcode_provider_core::ResolvedCredential::ApiKey;
        }
        if provider_name.contains("openrouter") {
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
            matches!(source, "bedrock" | "azure-openai")
                || source
                    .strip_prefix("openai-compatible:")
                    .and_then(crate::provider_catalog::openai_compatible_profile_by_id)
                    .is_some_and(|profile| profile.requires_api_key)
        }
    }

    /// Some providers only report usage at the end of the response. Count
    /// generated bytes as they arrive, independently of rendering/compaction.
    /// Resolve the rate once, not per delta or on the frame path.
    pub(super) fn note_output_for_cost(&mut self, delta: &str) {
        if delta.is_empty() || self.is_replay || self.cost.remote_call.pricing.is_some() {
            return;
        }
        if self.streaming.response_output.unreported_bytes == 0 {
            self.refresh_output_price();
        }
        self.streaming.response_output.unreported_bytes += delta.len();
    }

    pub(super) fn refresh_output_price(&mut self) {
        let pricing = self
            .metered_route()
            .and_then(|(source, model)| self.token_pricing(&source, &model));
        self.streaming.response_output.output_price = pricing.map(|p| p.completion_price as f32);
    }

    pub(super) fn observe_local_receipt(&mut self, nanos: Option<u64>) {
        let call = &mut self.cost.remote_call;
        call.pricing = Some(UsagePricingStatus::observe_receipt(call.pricing, nanos));
        call.unpriced = call.receipt_usd().is_none();
        self.streaming.response_output.pending_cost = if call.response_only {
            0.0
        } else {
            call.receipt_usd().unwrap_or(0.0) as f32
        };
        self.streaming.response_output.unreported_bytes = 0;
    }

    fn local_call_value(
        &mut self,
        usage: &jcode_provider_core::SimpleCompletionUsage,
    ) -> Option<f64> {
        if self.cost.remote_call.response_only {
            return None;
        }
        if self.cost.remote_call.pricing.is_some() {
            return self.cost.remote_call.receipt_usd();
        }
        if self.cost.remote_call.missing {
            return None;
        }
        let (source, model) = self.metered_route()?;
        let model = usage.resolved_model.as_deref().unwrap_or(&model);
        let price = self.token_pricing(&source, model)?;
        report_cost(price, usage, self.cost.remote_call.cache_write_ttls)
    }

    pub(super) fn preview_local_usage(
        &mut self,
        usage: &jcode_provider_core::SimpleCompletionUsage,
    ) {
        self.install_local_usage(usage);
        let amount = self.local_call_value(usage);
        self.cost.remote_call.unpriced = amount.is_none();
        self.streaming.response_output.pending_cost = amount.unwrap_or(0.0) as f32;
    }

    /// One merged request snapshot. Never borrow context or a cache layout
    /// from an earlier request when only the output direction is present.
    fn install_local_usage(&mut self, usage: &jcode_provider_core::SimpleCompletionUsage) {
        let call = &mut self.cost.remote_call;
        call.usage.clone_from(usage);
        call.prompt_tokens = usage
            .prompt(self.provider.name())
            .and_then(|p| p.checked_tokens());
        self.streaming.streaming_usage_call_reset_pending = false;
        self.streaming.streaming_input_tokens = usage.input_tokens.unwrap_or(0);
        self.streaming.streaming_cache_read_tokens = usage.cache_read_input_tokens;
        self.streaming.streaming_cache_creation_tokens = usage.cache_creation_input_tokens;
        self.streaming.streaming_context_stale =
            call.prompt_tokens.is_none() || call.prompt_invalidated;
    }

    /// Settle only reported counters, never rendered bytes or the last context.
    pub(super) fn settle_local_call(
        &mut self,
        usage: &jcode_provider_core::SimpleCompletionUsage,
        accepted: bool,
    ) {
        self.streaming.response_output.unreported_bytes = 0;
        self.streaming.response_output.pending_cost = 0.0;
        if usage.is_empty() && self.cost.remote_call.pricing.is_none() && !accepted {
            return;
        }
        if !usage.is_empty() {
            self.add_live_tokens(
                usage.input_tokens.unwrap_or(0),
                usage.output_tokens.unwrap_or(0),
            );
        }
        self.install_local_usage(usage);
        let prompt = self.cost.remote_call.prompt_tokens;
        self.cost.remote_call.missing = prompt.is_none() || usage.output_tokens.is_none();
        if !accepted || self.streaming.streaming_context_stale || prompt == Some(0) {
            // Keep observed cache buckets, but no failed, absent or empty
            // prompt establishes a fresh reusable prefix or renews a TTL.
            if usage.cache_read_input_tokens.is_some()
                || usage.cache_creation_input_tokens.is_some()
            {
                self.add_cache_counters(prompt, None);
            }
            if accepted {
                let stale = self.streaming.streaming_context_stale;
                self.withdraw_stream_prompt();
                self.streaming.streaming_context_stale = stale;
            }
        } else {
            // Tool paths can skip the footer.
            self.record_completed_stream_cache_usage();
            if self.stream_reusable_tokens() == 0 {
                self.retire_cache_baseline();
            }
        }
        if accepted {
            self.last_turn_input_tokens = self.current_stream_context_tokens();
        }
        let amount = self.local_call_value(usage);
        self.cost.remote_call.unpriced = amount.is_none();
        self.accrue_api_cost(amount);
        self.cost.settle_remote_call();
    }

    fn current_usage_cost(&self, pricing: UsagePricing) -> Option<f64> {
        pricing.cost_for_report(
            self.streaming.streaming_input_tokens,
            self.streaming.streaming_output_tokens,
            self.streaming.streaming_cache_read_tokens.unwrap_or(0),
            self.streaming.streaming_cache_creation_tokens.unwrap_or(0),
            self.cost.remote_call.cache_write_ttls,
        )
    }

    /// New daemons send a correction for a late provider receipt. Older
    /// daemons supply only counters: retain live previews, never price replay.
    pub(super) fn reprice_remote_call(&mut self) {
        let amount = if self.cost.remote_call.response_only {
            // Withdraw any preview. Even an exact final receipt belongs only
            // in the response footer, not in the session's metered total.
            None
        } else if self.cost.remote_call.pricing.is_some() || self.is_replay {
            self.cost.remote_call.receipt_usd()
        } else if let Some((source, model)) = self.metered_route() {
            self.token_pricing(&source, &model).and_then(|p| {
                report_cost(
                    p,
                    &self.cost.remote_call.usage,
                    self.cost.remote_call.cache_write_ttls,
                )
            })
        } else {
            // A subscription is not a free API key. Keep it out of the
            // metered total even if the next call switches credentials.
            None
        };
        let call = &mut self.cost.remote_call;
        let (prior, priced) = *call
            .prior_total
            .get_or_insert((self.cost.total_cost, self.cost.priced));
        call.unpriced = amount.is_none();
        self.cost.priced = priced || amount.is_some();
        self.cost.total_cost = prior + amount.unwrap_or(0.0);
    }

    /// Resolve the transport's price table and the provider-reported model.
    /// Never treat an OpenAI-compatible profile as a first-party OpenAI key.
    fn price_route(&self) -> Option<(String, String)> {
        use crate::tui::TuiState;
        // A hosted model/account observation is display metadata. Even an
        // exact match lacks the final call's service tier and cache TTL split.
        if self.cost.remote_call.response_only
            || self.is_serverless_session()
            || (!self.is_remote && self.provider.relays_remote_agent_activity())
        {
            return None;
        }
        let model = self
            .serving_route
            .as_ref()
            .map(|r| r.model.clone())
            .unwrap_or_else(|| <Self as TuiState>::provider_model(self));
        let label = <Self as TuiState>::provider_name(self);
        let source = crate::provider_activity::source_key_for_provider_label(
            &label,
            active_runtime_provider_key().as_deref(),
        );
        Some((source, model))
    }

    fn metered_route(&self) -> Option<(String, String)> {
        use crate::tui::TuiState;
        use jcode_provider_core::ResolvedCredential::ApiKey;
        let (source, model) = self.price_route()?;
        let billed = if !self.is_remote {
            self.local_route_is_metered(&source)
        } else if matches!(source.as_str(), "openai:api-key" | "claude:api-key") {
            self.remote_resolved_credential == Some(ApiKey)
        } else {
            source == "azure-openai"
                || remote_provider_is_inherently_billed(
                    &<Self as TuiState>::provider_name(self).to_lowercase(),
                )
        };
        billed.then_some((source, model))
    }

    fn token_pricing(&mut self, source: &str, model: &str) -> Option<UsagePricing> {
        let tier = self.cost.remote_call.tier.clone().or_else(|| {
            if self.is_remote {
                self.remote_service_tier.clone()
            } else {
                self.provider.service_tier()
            }
        });
        let key = format!("{source}|{model}|{}", tier.as_deref().unwrap_or(""));
        if self.cost.cached_price_model.as_ref() != Some(&key) {
            let rates = UsagePricing::resolve(source, model, tier.as_deref());
            // Retry misses after background catalog refresh. No generic rates.
            self.cost.cached_price_model = rates.map(|_| key);
            self.cost.cached_rates = rates;
        }
        self.cost.cached_rates
    }

    /// Display-only API-rate equivalent, independent of the payment method.
    pub(super) fn response_api_value(&mut self) -> Option<f64> {
        let call = &self.cost.remote_call;
        if self.is_replay || call.pricing.is_some() || call.missing {
            return call.receipt_usd();
        }
        let (source, model) = self.price_route()?;
        let pricing = self.token_pricing(&source, &model)?;
        self.current_usage_cost(pricing)
    }

    pub(super) fn compute_streaming_tps(&self) -> Option<f32> {
        if !crate::config::config().display.show_tps
            || self.streaming.streaming_tps_incomplete
            || self.cost.remote_call.tps_incomplete()
        {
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
    use super::UsagePricing;

    #[test]
    fn openai_cache_writes_replace_uncached_input_cost() {
        let pricing = UsagePricing::resolve("openai:api-key", "gpt-6-astra", None).unwrap();
        // 10K total = 2K ordinary + 6K cache reads + 2K cache writes.
        let cost = pricing.cost_for_usage(10_000, 100, 6_000, 2_000).unwrap();
        let expected = (2_000.0 * 10.0 + 6_000.0 + 2_000.0 * 12.5 + 100.0 * 50.0) / 1_000_000.0;
        assert!((cost - expected).abs() < 0.000001, "{cost} != {expected}");
        assert!((pricing.cost_for_usage(10_000, 0, 6_000, 0).unwrap() - 0.046).abs() < 0.000001);
    }
}
