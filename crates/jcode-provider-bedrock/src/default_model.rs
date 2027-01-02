use super::*;

impl BedrockProvider {
    /// The built-in default model used when nothing was configured: the shipped
    /// Claude flagship. Callers that find a strictly newer usable release in a
    /// live or cached catalog replace it via
    /// [`Self::replace_placeholder_default_model`]; it is never demoted to an
    /// older model.
    pub const PLACEHOLDER_DEFAULT_MODEL: &'static str = DEFAULT_MODEL;

    // Only confirmed source regions. Never map Canada or GovCloud to the US,
    // or Australia/Japan to a broader APAC profile. London is local-only.
    fn geographic_prefix(id: &str, region: Option<&str>) -> Option<&'static str> {
        match region? {
            "us-east-1" | "us-east-2" | "us-west-1" | "us-west-2" => Some("us."),
            // Opus 5.6 has no in-region route and only US geographic routing.
            _ if id == OPUS_5_6 => None,
            "eu-west-2" if id == OPUS_5_5 => Some(""),
            "eu-central-1" | "eu-central-2" | "eu-north-1" | "eu-south-1" | "eu-south-2"
            | "eu-west-1" | "eu-west-3" => Some("eu."),
            "ap-southeast-2" | "ap-southeast-4" => Some("au."),
            "ap-northeast-1" | "ap-northeast-3" => Some("jp."),
            _ => None,
        }
    }

    /// Geographic check for automatic choices, not a substitute for catalog
    /// availability. Explicit profiles (including global) and ARNs are opt-ins.
    pub fn is_default_model_eligible(model: &str, region: Option<&str>) -> bool {
        let model = model.trim();
        if model.contains('/') || model.starts_with("arn:") || !Self::is_bedrock_model_id(model) {
            return false;
        }
        let id = Self::normalize_model_id(model);
        if model == id {
            // A listed direct foundation model needs no profile unless we
            // resolve its bare ID to a model-specific route at request time.
            return !Self::is_adaptive_opus(&id) || Self::geographic_prefix(&id, region).is_some();
        }
        Self::geographic_prefix(&id, region)
            .is_some_and(|prefix| model.strip_prefix(prefix) == Some(id.as_str()))
    }

    /// Only rewrite bare IDs. Explicit profiles and ARNs pass through verbatim.
    pub(super) fn opus_default_route(model: &str, region: Option<&str>) -> Result<String> {
        if !Self::is_adaptive_opus(model) {
            return Ok(model.to_string());
        }
        let Some(prefix) = Self::geographic_prefix(model, region) else {
            anyhow::bail!(
                "No geography-safe {model} default for Bedrock region {region:?}. Choose an explicit inference profile with JCODE_BEDROCK_MODEL (global profiles allow worldwide routing), or choose a supported region."
            );
        };
        Ok(format!("{prefix}{model}"))
    }

    pub(super) fn catalog_has_route(&self, model: &str, region: Option<&str>) -> bool {
        let Ok(route) = Self::opus_default_route(model, region) else {
            return false;
        };
        // Seeing a foundation model or a global profile is not proof that its
        // geography-specific inference profile is available in this catalog.
        if Self::foundation_model_id_from_profile_id(&route).is_some() {
            return self
                .fetched_inference_profiles
                .read()
                .is_ok_and(|ids| ids.contains(&route));
        }
        self.fetched_models
            .read()
            .is_ok_and(|ids| ids.contains(&route))
            && self
                .profile_required_models
                .read()
                .is_ok_and(|ids| !ids.contains(&route))
    }

    /// Apply the caller's best available catalog route only before first use.
    /// An explicit selection is a pin even if it spells the placeholder exactly.
    pub fn replace_placeholder_default_model(&self, model: &str) -> bool {
        let model = model.trim();
        let region = Self::configured_region();
        if jcode_env::var_os("JCODE_BEDROCK_MODEL").is_some()
            || !Self::is_default_model_eligible(model, region.as_deref())
            || !self.catalog_has_route(model, region.as_deref())
        {
            return false;
        }
        // Keep the logical fallback bare until the SDK's actual region is known.
        let model = if Self::normalize_model_id(model) == DEFAULT_MODEL {
            DEFAULT_MODEL
        } else {
            model
        };
        let mut current = self.model.write().unwrap_or_else(|p| p.into_inner());
        if current.explicit || current.in_use || current.id == model {
            return false;
        }
        jcode_logging::info(&format!(
            "Bedrock default model {} -> {model} (newest flagship in catalog)",
            current.id
        ));
        current.id = model.to_string();
        true
    }

    #[cfg(any(feature = "aws-sdk", test))]
    pub(super) fn model_for_request(&self, region: Option<&str>) -> Result<String> {
        let mut current = self.model.write().unwrap_or_else(|p| p.into_inner());
        let route = Self::opus_default_route(&current.id, region)?;
        if !current.explicit && !Self::is_default_model_eligible(&route, region) {
            anyhow::bail!(
                "Automatic Bedrock model {route} is not safe for region {region:?}. Refresh the model list or choose an explicit inference profile."
            );
        }
        current.in_use = true;
        Ok(route)
    }

    /// Whether the provider has more than the unverified hardcoded known list.
    pub fn has_catalog(&self) -> bool {
        self.fetched_models
            .read()
            .is_ok_and(|models| !models.is_empty())
            || self
                .fetched_inference_profiles
                .read()
                .is_ok_and(|profiles| !profiles.is_empty())
    }
}
