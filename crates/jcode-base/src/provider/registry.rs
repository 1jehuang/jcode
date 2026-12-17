use super::*;

/// Centralizes runtime lookup and lifecycle decisions for provider slots that
/// can have more than one concrete runtime behind a single public provider.
///
/// Today the main case is `ActiveProvider::OpenRouter`: real OpenRouter and
/// direct OpenAI-compatible profiles share the OpenAI-compatible wire protocol,
/// but they are distinct runtime identities and must not overwrite each other.
pub(super) struct ProviderRegistry<'a> {
    provider: &'a MultiProvider,
}

impl<'a> ProviderRegistry<'a> {
    pub(super) fn new(provider: &'a MultiProvider) -> Self {
        Self { provider }
    }

    pub(super) fn real_openrouter(&self) -> Option<Arc<dyn Provider>> {
        self.provider
            .openrouter
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub(super) fn compatible_profile(&self, profile_id: &str) -> Option<Arc<dyn Provider>> {
        self.provider
            .openai_compatible_profiles
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(profile_id)
            .cloned()
    }

    pub(super) fn install_compatible_profile(
        &self,
        profile_id: impl Into<String>,
        runtime: Arc<dyn Provider>,
    ) {
        self.provider
            .openai_compatible_profiles
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(profile_id.into(), runtime);
    }

    pub(super) fn active_compatible_profile_id(&self) -> Option<String> {
        self.provider
            .active_openai_compatible_profile
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub(super) fn set_active_compatible_profile(&self, profile_id: impl Into<String>) {
        *self
            .provider
            .active_openai_compatible_profile
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(profile_id.into());
    }

    pub(super) fn clear_active_compatible_profile(&self) {
        *self
            .provider
            .active_openai_compatible_profile
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    pub(super) fn active_compatible_profile(&self) -> Option<Arc<dyn Provider>> {
        let profile_id = self.active_compatible_profile_id()?;
        self.compatible_profile(&profile_id)
    }

    /// Runtime that should execute requests for the public OpenRouter slot.
    pub(super) fn active_openrouter_execution(&self) -> Option<Arc<dyn Provider>> {
        self.active_compatible_profile()
            .or_else(|| self.real_openrouter())
    }

    pub(super) fn fork_compatible_profiles(
        &self,
    ) -> (HashMap<String, Arc<dyn Provider>>, Option<String>) {
        let profiles = self
            .provider
            .openai_compatible_profiles
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .map(|(k, p)| (k.clone(), p.fork()))
            .collect();
        (profiles, self.active_compatible_profile_id())
    }
}

/// Serializes `JCODE_ANTHROPIC_*` env bridge writes while instantiating
/// Anthropic runtimes so concurrent spawns cannot clobber each other.
pub(super) static ANTHROPIC_PROFILE_ENV_LOCK: LazyLock<Mutex<()>> =
    LazyLock::new(|| Mutex::new(()));

pub(super) fn instantiate_named_anthropic_profile(profile_name: &str) -> Result<Arc<dyn Provider>> {
    let _env_guard = ANTHROPIC_PROFILE_ENV_LOCK
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    crate::provider_catalog::apply_named_provider_profile_env(profile_name)?;
    let built = external::instantiate_expected_external_provider(external::ANTHROPIC_RUNTIME);
    crate::provider_catalog::clear_anthropic_profile_env();
    built.ok_or_else(|| anyhow::anyhow!("Anthropic runtime is not registered"))
}
