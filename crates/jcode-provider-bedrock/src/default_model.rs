use super::*;

impl BedrockProvider {
    /// The built-in default model used when nothing was configured: the shipped
    /// Claude flagship. Callers that find a strictly newer usable release in a
    /// live or cached catalog replace it via
    /// [`Self::replace_placeholder_default_model`]; it is never demoted to an
    /// older model.
    pub const PLACEHOLDER_DEFAULT_MODEL: &'static str = DEFAULT_MODEL;

    /// Swap the built-in flagship default for `model` (chosen by the caller from
    /// this provider's usable routes, strictly newer than the shipped default).
    /// No-op when `JCODE_BEDROCK_MODEL` is set or the current model is anything
    /// other than the built-in default, so explicit user, env and session
    /// choices always win. Returns whether it switched.
    pub fn replace_placeholder_default_model(&self, model: &str) -> bool {
        if jcode_env::var_os("JCODE_BEDROCK_MODEL").is_some()
            || model.trim().is_empty()
            // Resolve the built-in flagship against the runtime client's actual
            // region, not an automatically ranked global/foreign catalog route.
            || Self::normalize_model_id(model) == DEFAULT_MODEL
        {
            return false;
        }
        match self.model.write() {
            Ok(mut current) if current.as_str() == DEFAULT_MODEL && current.as_str() != model => {
                jcode_logging::info(&format!(
                    "Bedrock default model {DEFAULT_MODEL} -> {model} (newest flagship in catalog)"
                ));
                *current = model.to_string();
                true
            }
            _ => false,
        }
    }

    /// Whether a live or cached `ListFoundationModels` catalog is loaded. Without
    /// one, only the hardcoded known list is available and its availability
    /// flags (inference-profile requirements) are unverified.
    pub fn has_catalog(&self) -> bool {
        self.fetched_models
            .read()
            .map(|models| !models.is_empty())
            .unwrap_or(false)
    }
}
