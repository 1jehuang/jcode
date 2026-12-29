//! Keep the configured tier across model switches, but send only supported tiers.

use super::OpenAIProvider;
use anyhow::Result;
use jcode_provider_core::Provider;

impl OpenAIProvider {
    pub(super) fn normalize_service_tier(raw: &str) -> Result<Option<String>> {
        let value = raw.trim().to_ascii_lowercase();
        if value.is_empty() {
            return Ok(None);
        }

        match value.as_str() {
            "fast" | "priority" => Ok(Some("priority".to_string())),
            "ultrafast" | "ultra" | "ultra-fast" => Ok(Some("ultrafast".to_string())),
            "flex" => Ok(Some("flex".to_string())),
            "default" | "auto" | "none" | "off" | "standard" => Ok(None),
            other => anyhow::bail!(
                "Unsupported OpenAI service tier '{}'; expected priority|fast|ultrafast|flex|standard|default|off",
                other
            ),
        }
    }

    pub(super) fn load_service_tier(raw: Option<&str>) -> Option<String> {
        let raw = raw?;
        match Self::normalize_service_tier(raw) {
            Ok(value) => value,
            Err(err) => {
                jcode_base::logging::warn(&format!(
                    "{}; ignoring configured service tier override",
                    err
                ));
                None
            }
        }
    }

    pub(super) fn supports_service_tier(&self, model: &str, tier: &str) -> bool {
        if tier == "flex" {
            return true;
        }
        let model = jcode_provider_core::model_id::canonical(model);
        let tiers = self
            .model_service_tiers
            .read()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(advertised) = tiers
            .get(&model)
            .or_else(|| tiers.get(jcode_provider_core::model_id::slash_base(&model)))
        {
            return advertised.iter().any(|id| id == tier);
        }
        tier != "ultrafast"
            || jcode_provider_core::service_tier::openai_model_supports_ultrafast(&model)
    }

    pub(super) fn effective_service_tier(&self, model: &str) -> Option<String> {
        self.service_tier
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .filter(|tier| self.supports_service_tier(model, tier))
    }

    pub(super) fn warn_unsupported_service_tier(&self) {
        let model = self.model();
        let stored = self
            .service_tier
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(tier) = stored.filter(|tier| !self.supports_service_tier(&model, tier)) {
            jcode_base::logging::warn(&format!(
                "OpenAI model '{model}' does not advertise configured service tier '{tier}'; omitting it from requests (configuration unchanged)"
            ));
        }
    }
}
