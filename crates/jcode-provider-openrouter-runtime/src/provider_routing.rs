//! OpenRouter routing defaults, environment overlay, and endpoint selection.

use super::*;

impl OpenRouterProvider {
    /// Config supplies defaults, while explicitly configured environment controls win.
    pub(super) fn parse_provider_routing() -> ProviderRouting {
        Self::provider_routing_with_config(&jcode_base::config::config().provider)
    }

    pub(super) fn provider_routing_with_config(
        pc: &jcode_base::config::ProviderConfig,
    ) -> ProviderRouting {
        let mut routing = ProviderRouting {
            order: pc
                .openrouter_provider
                .clone()
                .filter(|order| !order.is_empty()),
            allow_fallbacks: !pc.openrouter_no_fallback.unwrap_or(false),
            sort: pc
                .openrouter_sort
                .as_deref()
                .and_then(ProviderRouting::validated_sort)
                .map(str::to_string),
            max_price: pc
                .openrouter_max_price
                .filter(|price| price.is_finite() && *price >= 0.0),
            quantizations: pc.openrouter_quantizations.clone(),
            ..Default::default()
        };
        let env = jcode_provider_openrouter::parse_provider_routing_from_env();
        if env.order.is_some() {
            routing.order = env.order;
        }
        if env.sort.is_some() {
            routing.sort = env.sort;
        }
        if env.max_price.is_some() {
            routing.max_price = env.max_price;
        }
        if env.quantizations.is_some() {
            routing.quantizations = env.quantizations;
        }
        if !env.allow_fallbacks {
            routing.allow_fallbacks = false;
        }
        routing
    }

    pub(super) async fn effective_routing(&self, model: &str) -> ProviderRouting {
        if !self.supports_provider_features {
            return ProviderRouting::default();
        }

        let mut base = self.provider_routing.read().await.clone();
        base.sort = base
            .sort
            .as_deref()
            .and_then(ProviderRouting::validated_sort)
            .map(str::to_string);
        // An explicit order wins over endpoint sorting. Never send both.
        if base.order.is_some() {
            base.sort = None;
        }
        let pin = self
            .provider_pin
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();

        if let Some(pin) = pin
            && pin.model == model
        {
            // Once OpenRouter has actually served a request for this model from a
            // concrete provider, stick to that provider for the rest of the
            // session. Re-selecting a provider per request would route to a
            // backend with a cold KV cache, so we pin the observed provider and
            // disable fallbacks to keep prompt-prefix caching warm.
            let use_pin = match pin.source {
                PinSource::Explicit => true,
                // Honor an explicit user-configured order only when the user
                // actively narrowed routing themselves; otherwise the observed
                // session provider wins so the cache stays warm.
                PinSource::Observed => base.order.is_none(),
            };

            if use_pin {
                let mut routing = base.clone();
                routing.sort = None;
                routing.order = Some(vec![pin.provider.clone()]);
                // Pin hard: an explicit pin honors its own fallback preference,
                // an observed (session) pin always disables fallbacks so every
                // turn reuses the same upstream provider and its KV cache.
                match pin.source {
                    PinSource::Explicit if pin.allow_fallbacks => {}
                    _ => routing.allow_fallbacks = false,
                }
                return routing;
            }
        }

        if base.order.is_some() {
            return base;
        }

        // A configured sort is already a complete strategy. Do not fetch or
        // attach a ranked endpoint order (including the Kimi fallback order).
        if base.sort.is_some() {
            return base;
        }

        let ranked = {
            let mut endpoints = load_endpoints_disk_cache(model).or_else(|| {
                let cache = self.endpoints_cache.try_read().ok()?;
                cache.get(model).map(|(_, eps)| eps.clone())
            });

            // Fetch endpoints from API if no cache available
            if endpoints.is_none()
                && let Ok(fetched) = self.fetch_endpoints(model).await
                && !fetched.is_empty()
            {
                endpoints = Some(fetched);
            }

            Self::rank_providers_from_endpoints(&endpoints.unwrap_or_default())
        };
        if !ranked.is_empty() {
            let mut routing = base.clone();
            routing.order = Some(ranked);
            return routing;
        }

        if Self::is_kimi_model(model) {
            let mut routing = base.clone();
            routing.order = Some(
                KIMI_FALLBACK_PROVIDERS
                    .iter()
                    .map(|p| (*p).to_string())
                    .collect(),
            );
            routing.allow_fallbacks = false;
            return routing;
        }

        let mut routing = base.clone();
        if routing.sort.is_none() {
            routing.sort = Some("throughput".to_string());
        }
        routing
    }
}
