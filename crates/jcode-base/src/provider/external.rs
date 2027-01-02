//! Composition-root registry for externally-implemented provider runtimes.
//!
//! Provider runtime implementations are being moved out of `jcode-base` into
//! downstream crates (e.g. `jcode-provider-gemini-runtime`) so that editing a
//! provider no longer rebuilds the base -> app-core -> tui -> root spine.
//! Because those crates sit *downstream* of base, base cannot name their
//! concrete types. Instead, the binary's composition root (`src/cli/startup.rs`)
//! registers a factory here before any `MultiProvider` is constructed, and
//! base instantiates through the registry.
//!
//! This is deliberately a process-global registry rather than constructor
//! injection: `MultiProvider` is constructed from many call sites (startup,
//! post-auth hot-init, TUI onboarding/overnight flows), and threading factories
//! through each would couple all of them to the full provider set. The
//! registry is written once at startup and read-only afterwards.

use super::Provider;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

/// Registry key for the Gemini provider runtime.
pub const GEMINI_RUNTIME: &str = "gemini";

/// Registry key for the Cursor provider runtime.
pub const CURSOR_RUNTIME: &str = "cursor";

/// Registry key for the Antigravity provider runtime.
pub const ANTIGRAVITY_RUNTIME: &str = "antigravity";

/// Registry key for the GitHub Copilot provider runtime.
pub const COPILOT_RUNTIME: &str = "copilot";

/// Registry key for the direct Anthropic API provider runtime.
pub const ANTHROPIC_RUNTIME: &str = "anthropic";

/// Registry key for the OpenAI (Codex) provider runtime.
pub const OPENAI_RUNTIME: &str = "openai";

/// Registry key for the Grok Build (Grok CLI subscription) HTTP runtime.
pub const GROK_BUILD_RUNTIME: &str = "grok-build";

/// Construction spec for the OpenRouter / OpenAI-compatible runtime family.
/// Unlike the other providers, one concrete runtime type serves several
/// distinct identities (the real OpenRouter aggregator, a pinned OpenRouter
/// API-key runtime, and direct OpenAI-compatible profile endpoints), so the
/// composition root registers one parameterized factory instead of one
/// zero-arg factory per identity.
#[derive(Debug, Clone)]
pub enum OpenRouterRuntimeSpec {
    /// Environment-derived default runtime (`OpenRouterProvider::new()`).
    Default,
    /// Real OpenRouter aggregator pinned to the OPENROUTER_API_KEY route.
    OpenRouterApiKey,
    /// Direct OpenAI-compatible profile endpoint (DeepSeek, NVIDIA NIM, ...).
    CompatibleProfile(crate::provider_catalog::OpenAiCompatibleProfile),
    /// User-defined named OpenAI-compatible provider from config
    /// (`[providers.<name>]` in config.toml).
    NamedProfile {
        name: String,
        config: crate::config::NamedProviderConfig,
    },
}

/// Factories are fallible: a runtime whose constructor needs credentials
/// (e.g. Copilot's GitHub token load) returns `None` when they are absent
/// or invalid, and callers treat that like an unavailable provider.
type Factory = Arc<dyn Fn() -> Option<Arc<dyn Provider>> + Send + Sync>;
type OpenRouterFactory =
    Arc<dyn Fn(OpenRouterRuntimeSpec) -> anyhow::Result<Arc<dyn Provider>> + Send + Sync>;

fn openrouter_factory_slot() -> &'static RwLock<Option<OpenRouterFactory>> {
    static SLOT: OnceLock<RwLock<Option<OpenRouterFactory>>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(None))
}

/// Register the parameterized OpenRouter/OpenAI-compatible runtime factory.
pub fn register_openrouter_factory<F>(factory: F)
where
    F: Fn(OpenRouterRuntimeSpec) -> anyhow::Result<Arc<dyn Provider>> + Send + Sync + 'static,
{
    *openrouter_factory_slot()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::new(factory));
}

/// Background OpenAI-compatible profile catalog refresh, implemented by the
/// OpenRouter runtime crate and registered by the composition root. Base's
/// route-building path calls this on a display cache miss; when unregistered
/// (e.g. minimal test binaries) the refresh is skipped gracefully.
type ProfileCatalogRefresh = Arc<
    dyn Fn(crate::provider_catalog::OpenAiCompatibleProfile, &'static str) -> bool + Send + Sync,
>;

fn profile_catalog_refresh_slot() -> &'static RwLock<Option<ProfileCatalogRefresh>> {
    static SLOT: OnceLock<RwLock<Option<ProfileCatalogRefresh>>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(None))
}

/// Register the background profile-catalog refresh scheduler.
pub fn register_profile_catalog_refresh<F>(refresh: F)
where
    F: Fn(crate::provider_catalog::OpenAiCompatibleProfile, &'static str) -> bool
        + Send
        + Sync
        + 'static,
{
    *profile_catalog_refresh_slot()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::new(refresh));
}

/// Background refresh of the standard public OpenRouter catalog, implemented
/// by the OpenRouter runtime crate. Same graceful-no-op contract as
/// [`maybe_schedule_profile_catalog_refresh`].
type StandardCatalogRefresh = Arc<dyn Fn(&'static str) -> bool + Send + Sync>;

fn standard_catalog_refresh_slot() -> &'static RwLock<Option<StandardCatalogRefresh>> {
    static SLOT: OnceLock<RwLock<Option<StandardCatalogRefresh>>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(None))
}

/// Register the standard OpenRouter catalog refresh scheduler.
pub fn register_standard_openrouter_catalog_refresh<F>(refresh: F)
where
    F: Fn(&'static str) -> bool + Send + Sync + 'static,
{
    *standard_catalog_refresh_slot()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Arc::new(refresh));
}

/// Schedule a background refresh of the standard OpenRouter catalog.
pub(crate) fn maybe_schedule_standard_openrouter_catalog_refresh(context: &'static str) -> bool {
    let refresh = standard_catalog_refresh_slot()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    match refresh {
        Some(refresh) => refresh(context),
        None => false,
    }
}

/// Schedule a background catalog refresh for a direct OpenAI-compatible
/// profile. Returns false when no scheduler is registered or the refresh was
/// not started.
pub(crate) fn maybe_schedule_profile_catalog_refresh(
    profile: crate::provider_catalog::OpenAiCompatibleProfile,
    context: &'static str,
) -> bool {
    let refresh = profile_catalog_refresh_slot()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    match refresh {
        Some(refresh) => refresh(profile, context),
        None => false,
    }
}

/// Instantiate an OpenRouter/OpenAI-compatible runtime for `spec`.
///
/// Errors either bubble the runtime constructor's failure or report the
/// missing composition-root registration.
pub fn instantiate_openrouter_runtime(
    spec: OpenRouterRuntimeSpec,
) -> anyhow::Result<Arc<dyn Provider>> {
    let factory = openrouter_factory_slot()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    match factory {
        Some(factory) => factory(spec),
        None => anyhow::bail!(
            "no OpenRouter runtime factory registered; the composition root must call \
             register_openrouter_factory() at startup"
        ),
    }
}

fn registry() -> &'static RwLock<HashMap<&'static str, Factory>> {
    static REGISTRY: OnceLock<RwLock<HashMap<&'static str, Factory>>> = OnceLock::new();
    REGISTRY.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Register a factory for an externally-implemented provider runtime.
///
/// Call this from the binary's composition root before any provider selection
/// runs. Registering the same key again replaces the previous factory (useful
/// for tests).
pub fn register_external_provider<F>(key: &'static str, factory: F)
where
    F: Fn() -> Arc<dyn Provider> + Send + Sync + 'static,
{
    register_external_provider_fallible(key, move || Some(factory()));
}

/// Register a fallible factory for an externally-implemented provider runtime.
///
/// Use this for runtimes whose construction can fail (e.g. a credential load);
/// returning `None` is treated as "provider unavailable" rather than a wiring
/// bug.
pub fn register_external_provider_fallible<F>(key: &'static str, factory: F)
where
    F: Fn() -> Option<Arc<dyn Provider>> + Send + Sync + 'static,
{
    registry()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(key, Arc::new(factory));
}

/// Whether a runtime factory has been registered for `key`.
pub fn external_provider_registered(key: &str) -> bool {
    registry()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .contains_key(key)
}

/// Instantiate a registered external provider runtime.
///
/// Returns `None` when no factory is registered. Callers that already verified
/// credentials should treat `None` as a wiring bug and log it: the binary
/// forgot to register the runtime at startup.
pub fn instantiate_external_provider(key: &str) -> Option<Arc<dyn Provider>> {
    let factory = registry()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(key)
        .cloned()?;
    factory()
}

/// Instantiate `key`, logging a wiring warning when credentials exist but the
/// runtime was never registered by the composition root.
pub(crate) fn instantiate_expected_external_provider(key: &str) -> Option<Arc<dyn Provider>> {
    let provider = instantiate_external_provider(key);
    if matches!(key, ANTHROPIC_RUNTIME | OPENAI_RUNTIME)
        && let Some(provider) = &provider
        && let Err(error) = provider.set_oauth_account(None)
    {
        crate::logging::warn(&format!(
            "Cannot initialize {key} with its saved default: {error:#}"
        ));
        return None;
    }
    if provider.is_none() {
        crate::logging::warn(&format!(
            "{key} credentials are available but no {key} provider runtime is registered; \
             the composition root must call register_external_provider() at startup"
        ));
    }
    provider
}

/// Negotiated wire choices for one route within one hosted turn. Nothing here
/// is an access decision, a credential, a provider reply or a retry permit.
#[derive(Default)]
pub struct TenantNativeFallbacks {
    pub plan_model: Option<&'static str>,
    pub persistent_at_max: bool,
}

/// Explicit, request-owner supplied credentials for a native cloud transport.
/// Never resolved from the process environment or local account stores.
#[derive(Clone)]
pub struct TenantNativeProviderSpec {
    pub model: String,
    /// Only an implicit gateway default may be replaced by a compatible model.
    /// Account failover permission does not imply model substitution permission.
    pub allow_model_fallback: bool,
    /// Only the turn owner can opt in to cross-request reuse. Standalone
    /// providers do not know where a new turn begins.
    pub fallbacks: Option<Arc<RwLock<TenantNativeFallbacks>>>,
    pub access_token: String,
    pub oauth: bool,
    pub account_id: Option<String>,
    /// Complete endpoint URL, for explicitly configured gateways and tests.
    pub endpoint: Option<String>,
}

impl TenantNativeProviderSpec {
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(!self.model.trim().is_empty(), "tenant model is empty");
        anyhow::ensure!(
            !self.access_token.trim().is_empty(),
            "tenant credential is empty"
        );
        if let Some(endpoint) = &self.endpoint {
            let url = url::Url::parse(endpoint)?;
            anyhow::ensure!(
                matches!(url.scheme(), "http" | "https") && url.host_str().is_some(),
                "invalid tenant native endpoint"
            );
        }
        Ok(())
    }
}

type TenantNativeFactory =
    Arc<dyn Fn(TenantNativeProviderSpec) -> anyhow::Result<Arc<dyn Provider>> + Send + Sync>;
fn tenant_native_registry() -> &'static RwLock<HashMap<&'static str, TenantNativeFactory>> {
    static REGISTRY: OnceLock<RwLock<HashMap<&'static str, TenantNativeFactory>>> = OnceLock::new();
    REGISTRY.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Register native tenant transport construction at the composition root.
pub fn register_tenant_native_factory<F>(key: &'static str, factory: F)
where
    F: Fn(TenantNativeProviderSpec) -> anyhow::Result<Arc<dyn Provider>> + Send + Sync + 'static,
{
    tenant_native_registry()
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .insert(key, Arc::new(factory));
}

/// Construct an isolated native runtime, without falling back to local credentials.
pub fn instantiate_tenant_native_provider(
    key: &str,
    spec: TenantNativeProviderSpec,
) -> anyhow::Result<Arc<dyn Provider>> {
    spec.validate()?;
    let factory = tenant_native_registry()
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .get(key)
        .cloned();
    match factory {
        Some(factory) => factory(spec),
        None => anyhow::bail!("no tenant native runtime factory registered for {key}"),
    }
}
