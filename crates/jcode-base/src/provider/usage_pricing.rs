//! One response, one price. Use the transport's token convention, not the
//! model's name: a Claude model served by OpenRouter has inclusive input.
use super::metered_pricing_for_source_with_tier;
use jcode_provider_core::{RouteCostSource, pricing::long_context_rates};

/// Resolved USD per million token rates. Keep the request-size policy with the
/// prices so cached TUI estimates and terminal ledger records cannot diverge.
#[derive(Clone, Copy, Debug)]
pub struct UsagePricing {
    pub prompt_price: f64,
    pub completion_price: f64,
    pub cache_read_price: Option<f64>,
    cache_write_price: Option<f64>,
    split: bool,
    anthropic: bool,
    long_context: Option<(u64, f64, f64)>,
}

impl UsagePricing {
    pub fn resolve(source: &str, model: &str, tier: Option<&str>) -> Option<Self> {
        let price = metered_pricing_for_source_with_tier(source, model, tier)?;
        let per_million = |micros: u64| micros as f64 / 1_000_000.0;
        let prompt_price = per_million(price.input_price_per_mtok_micros?);
        let anthropic = source == "claude:api-key";
        let cache_write_price =
            if source == "openai:api-key" && price.source == RouteCostSource::PublicApiPricing {
                Some(prompt_price * 1.25)
            } else {
                price.cache_write_price_per_mtok_micros.map(per_million)
            };
        Some(Self {
            prompt_price,
            completion_price: per_million(price.output_price_per_mtok_micros?),
            cache_read_price: price.cache_read_price_per_mtok_micros.map(per_million),
            cache_write_price,
            split: jcode_provider_core::input_includes_cache(source) == Some(false),
            anthropic,
            long_context: long_context_rates(source, model, tier),
        })
    }

    /// Use this only when replaying aggregate history with no per-call sizes.
    /// Never turn a month's worth of short calls into one long-context call.
    pub fn without_context_premium(mut self) -> Self {
        self.long_context = None;
        self
    }

    /// Price reported usage, never substituting this machine's configured
    /// retention for a response which may have run on another host.
    pub fn cost_for_report(
        self,
        input: u64,
        output: u64,
        read: u64,
        write: u64,
        ttls: Option<crate::message::CacheWriteTtls>,
    ) -> Option<f64> {
        if !self.anthropic {
            return self.cost_for_usage(input, output, read, write);
        }
        let ttls = match ttls {
            Some(value) => value,
            None if write > 0 => return None,
            None => crate::message::CacheWriteTtls::default(),
        };
        let (usd, complete) =
            self.anthropic_cost(input, output, read, write, ttls.five_minutes, ttls.one_hour)?;
        complete.then_some(usd)
    }

    /// Legacy estimate for callers without a per-response TTL breakdown.
    pub fn cost_for_usage(self, input: u64, output: u64, read: u64, write: u64) -> Option<f64> {
        let writes = if write == 0 {
            0.0
        } else if self.anthropic {
            let factor = if super::super::anthropic::is_cache_ttl_1h() {
                2.0
            } else {
                1.25
            };
            write as f64 * self.prompt_price * factor
        } else {
            write as f64 * self.cache_write_price?
        };
        self.cost(input, output, read, write, writes)
    }

    /// Messages reports both write TTLs. Incomplete breakdowns retain only
    /// the known subtotal, but still count every write toward prompt length.
    pub fn anthropic_cost(
        self,
        input: u64,
        output: u64,
        read: u64,
        write: u64,
        five: u64,
        hour: u64,
    ) -> Option<(f64, bool)> {
        let known = five.checked_add(hour) == Some(write);
        let writes = if known {
            (five as f64 * 1.25 + hour as f64 * 2.0) * self.prompt_price
        } else {
            0.0
        };
        self.cost(input, output, read, write, writes)
            .map(|usd| (usd, known))
    }

    fn cost(self, input: u64, output: u64, read: u64, write: u64, writes: f64) -> Option<f64> {
        let cached = read.checked_add(write)?;
        let (fresh, prompt) = if self.split {
            (input, input.checked_add(cached)?)
        } else {
            (input.checked_sub(cached)?, input)
        };
        let reads = if read == 0 {
            0.0
        } else {
            read as f64 * self.cache_read_price?
        };
        let (input_multiplier, output_multiplier) = match self.long_context {
            Some((threshold, i, o)) if prompt > threshold => (i, o),
            _ => (1.0, 1.0),
        };
        let cost = ((fresh as f64 * self.prompt_price + reads + writes) * input_multiplier
            + output as f64 * self.completion_price * output_multiplier)
            / 1_000_000.0;
        (cost.is_finite() && cost >= 0.0).then_some(cost)
    }
}

/// Estimated standard-tier USD for one response, not a session total.
pub fn metered_usage_cost_usd(
    source_key: &str,
    model: &str,
    input: u64,
    output: u64,
    cache_read: u64,
    cache_creation: u64,
) -> Option<f64> {
    UsagePricing::resolve(source_key, model, None)?.cost_for_usage(
        input,
        output,
        cache_read,
        cache_creation,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_charge_each_token_once_at_the_actual_context_and_speed() {
        for model in ["gpt-6.2-astra", "gpt-6.3-astra-2026-12-01"] {
            let pricing = UsagePricing::resolve("openai:api-key", model, Some("priority")).unwrap();
            let short = pricing
                .cost_for_usage(272_000, 1_000, 250_000, 20_000)
                .unwrap();
            assert!((short - 0.712).abs() < 1e-10);
            let long = pricing
                .cost_for_usage(272_001, 1_000, 250_000, 20_000)
                .unwrap();
            assert!((long - 1.384032).abs() < 1e-10);
            assert_eq!(pricing.cost_for_usage(50, 0, 40, 11), None);
            assert_eq!(pricing.cost_for_usage(50, 0, u64::MAX, 1), None);
            assert_eq!(
                pricing
                    .without_context_premium()
                    .cost_for_usage(1_000_000, 0, 0, 0),
                Some(16.0)
            );
        }
    }

    #[test]
    fn anthropic_size_includes_reads_and_both_write_ttls() {
        let pricing = UsagePricing::resolve("claude:api-key", "claude-haiku-5-5", None).unwrap();
        let cost = |n| {
            pricing
                .anthropic_cost(n, 10_000, 70_000, 20_000, 10_000, 10_000)
                .unwrap()
        };
        assert!((cost(10_000).0 - 0.00995).abs() < 1e-10);
        assert!((cost(10_001).0 - 0.0497505).abs() < 1e-10);
        assert!(cost(10_000).1);
    }

    #[test]
    fn future_models_use_only_matching_catalog_rates_including_writes() {
        super::super::tests::with_clean_provider_test_env(|| {
            let rate = crate::model_pricing::ModelCost {
                input_usd_per_mtok: 4.0,
                output_usd_per_mtok: 20.0,
                cache_read_usd_per_mtok: Some(0.25),
                cache_write_usd_per_mtok: Some(7.0),
            };
            crate::model_pricing::save_test_cache(&[
                ("openai", "future-priced-model", rate),
                ("deepseek", "future-priced-model", rate),
                (
                    "openai",
                    "no-write-price",
                    crate::model_pricing::ModelCost {
                        cache_write_usd_per_mtok: None,
                        ..rate
                    },
                ),
            ]);
            for source in ["openai:api-key", "openai-compatible:deepseek"] {
                assert!(
                    UsagePricing::resolve(source, "future-priced-model", Some("priority"))
                        .is_none()
                );
                let pricing = UsagePricing::resolve(source, "future-priced-model", None).unwrap();
                assert_eq!(
                    pricing.cost_for_usage(1_000_000, 0, 400_000, 100_000),
                    Some(2.8)
                );
            }
            let pricing = UsagePricing::resolve("openai:api-key", "no-write-price", None).unwrap();
            assert_eq!(pricing.cost_for_usage(100, 0, 0, 1), None);
            assert_eq!(pricing.cost_for_usage(0, 0, 0, 0), Some(0.0));
        });
    }
}
