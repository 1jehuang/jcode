#![deny(unsafe_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginProviderAuthKind {
    OAuth,
    ApiKey,
    DeviceCode,
    Cli,
    Hybrid,
    Local,
}

impl LoginProviderAuthKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::OAuth => "OAuth",
            Self::ApiKey => "API key",
            Self::DeviceCode => "device code",
            Self::Cli => "CLI",
            Self::Hybrid => "API key / CLI",
            Self::Local => "local endpoint",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginProviderTarget {
    AutoImport,
    Jcode,
    Claude,
    ClaudeApiKey,
    OpenAi,
    OpenAiApiKey,
    OpenRouter,
    Bedrock,
    Azure,
    OpenAiCompatible(OpenAiCompatibleProfile),
    Cursor,
    GrokBuild,
    Copilot,
    Gemini,
    Antigravity,
    Google,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginProviderAuthStateKey {
    ExternalImport,
    Jcode,
    Anthropic,
    OpenAi,
    Azure,
    Bedrock,
    OpenRouterLike,
    Copilot,
    Gemini,
    Antigravity,
    Cursor,
    GrokBuild,
    Google,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginProviderSurface {
    CliLogin,
    TuiLogin,
    ServerBootstrap,
    AutoInit,
    AuthStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoginProviderSurfaceOrder {
    pub cli_login: Option<u8>,
    pub tui_login: Option<u8>,
    pub server_bootstrap: Option<u8>,
    pub auto_init: Option<u8>,
    pub auth_status: Option<u8>,
}

impl LoginProviderSurfaceOrder {
    pub const fn new(
        cli_login: Option<u8>,
        tui_login: Option<u8>,
        server_bootstrap: Option<u8>,
        auto_init: Option<u8>,
        auth_status: Option<u8>,
    ) -> Self {
        Self {
            cli_login,
            tui_login,
            server_bootstrap,
            auto_init,
            auth_status,
        }
    }

    pub const fn for_surface(self, surface: LoginProviderSurface) -> Option<u8> {
        match surface {
            LoginProviderSurface::CliLogin => self.cli_login,
            LoginProviderSurface::TuiLogin => self.tui_login,
            LoginProviderSurface::ServerBootstrap => self.server_bootstrap,
            LoginProviderSurface::AutoInit => self.auto_init,
            LoginProviderSurface::AuthStatus => self.auth_status,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoginProviderDescriptor {
    pub id: &'static str,
    pub display_name: &'static str,
    pub auth_kind: LoginProviderAuthKind,
    pub auth_state_key: LoginProviderAuthStateKey,
    pub auth_status_method: &'static str,
    pub aliases: &'static [&'static str],
    pub menu_detail: &'static str,
    pub recommended: bool,
    pub target: LoginProviderTarget,
    pub order: LoginProviderSurfaceOrder,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenAiCompatibleProfile {
    pub id: &'static str,
    pub display_name: &'static str,
    pub api_base: &'static str,
    pub api_key_env: &'static str,
    pub env_file: &'static str,
    pub setup_url: &'static str,
    pub default_model: Option<&'static str>,
    pub requires_api_key: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedOpenAiCompatibleProfile {
    pub id: String,
    pub display_name: String,
    pub api_base: String,
    pub api_key_env: String,
    pub env_file: String,
    pub setup_url: String,
    pub default_model: Option<String>,
    pub requires_api_key: bool,
}

mod api_key_detect;
mod catalog;
mod muse;

pub use api_key_detect::{
    AMBIGUOUS_SK_CANDIDATES, ApiKeyDetection, chat_key_warning, detect_api_key_provider,
    format_api_key_candidates, is_api_key_login_provider, is_auto_api_key_login_alias,
    is_standalone_api_key, normalize_pasted_api_key, redact_key_tokens,
    resolve_api_key_provider_input,
};
pub use catalog::*;
use catalog::{LOGIN_PROVIDERS, OPENAI_COMPAT_PROFILES};
pub use muse::{
    META_MUSE_LOGIN_PROVIDER, META_MUSE_PROFILE, MUSE_SUBSCRIPTION_LOGIN_PROVIDER,
    MUSE_SUBSCRIPTION_PROFILE,
};

pub fn openai_compatible_profiles() -> &'static [OpenAiCompatibleProfile] {
    &OPENAI_COMPAT_PROFILES
}

pub fn login_providers() -> &'static [LoginProviderDescriptor] {
    &LOGIN_PROVIDERS
}

fn login_providers_for_surface(surface: LoginProviderSurface) -> Vec<LoginProviderDescriptor> {
    let mut providers = login_providers()
        .iter()
        .copied()
        .filter(|provider| provider.order.for_surface(surface).is_some())
        .collect::<Vec<_>>();
    providers.sort_by_key(|provider| provider.order.for_surface(surface).unwrap_or(u8::MAX));
    providers
}

pub fn cli_login_providers() -> Vec<LoginProviderDescriptor> {
    login_providers_for_surface(LoginProviderSurface::CliLogin)
}

pub fn tui_login_providers() -> Vec<LoginProviderDescriptor> {
    login_providers_for_surface(LoginProviderSurface::TuiLogin)
}

pub fn server_bootstrap_login_providers() -> Vec<LoginProviderDescriptor> {
    login_providers_for_surface(LoginProviderSurface::ServerBootstrap)
}

pub fn auto_init_login_providers() -> Vec<LoginProviderDescriptor> {
    login_providers_for_surface(LoginProviderSurface::AutoInit)
}

pub fn auth_status_login_providers() -> Vec<LoginProviderDescriptor> {
    login_providers_for_surface(LoginProviderSurface::AuthStatus)
}

pub fn resolve_login_provider(input: &str) -> Option<LoginProviderDescriptor> {
    let normalized = normalize_provider_input(input)?;
    login_providers().iter().copied().find(|provider| {
        provider.id == normalized || provider.aliases.iter().any(|alias| *alias == normalized)
    })
}

/// Resolve a login provider by id, alias, or display name.
///
/// Login completion events carry the human-readable provider label (e.g.
/// "Anthropic API") rather than the canonical id/alias, so the stricter
/// [`resolve_login_provider`] (id/alias only) misses them. Auth-change routing
/// needs to map those labels back to a provider id; matching the display name
/// here keeps the post-login model refresh attributed to the correct provider.
pub fn resolve_login_provider_loose(input: &str) -> Option<LoginProviderDescriptor> {
    if let Some(provider) = resolve_login_provider(input) {
        return Some(provider);
    }
    let normalized = normalize_provider_input(input)?;
    login_providers()
        .iter()
        .copied()
        .find(|provider| provider.display_name.to_ascii_lowercase() == normalized)
}

pub fn resolve_login_selection(
    input: &str,
    providers: &[LoginProviderDescriptor],
) -> Option<LoginProviderDescriptor> {
    let trimmed = input.trim();
    if let Ok(index) = trimmed.parse::<usize>() {
        return index
            .checked_sub(1)
            .and_then(|idx| providers.get(idx))
            .copied();
    }

    let provider = resolve_login_provider(trimmed)?;
    providers
        .iter()
        .copied()
        .find(|candidate| candidate.id == provider.id)
}

pub fn is_safe_env_key_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

pub fn is_safe_env_file_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.contains('\\')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
}

pub fn normalize_api_base(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let parsed = url::Url::parse(trimmed).ok()?;
    let scheme = parsed.scheme();
    if scheme != "https" && scheme != "http" {
        return None;
    }

    if scheme == "http" {
        let host = parsed.host_str()?;
        if !allows_insecure_http_host(host) {
            return None;
        }
    }

    // A slash after '?' or '#' belongs to the value, not the base path.
    let (base, suffix) = trimmed.split_at(trimmed.find(['?', '#']).unwrap_or(trimmed.len()));
    Some(format!("{}{suffix}", base.trim_end_matches('/')))
}

fn allows_insecure_http_host(host: &str) -> bool {
    let host = host.trim();
    let host = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    let host_lower = host.to_ascii_lowercase();
    if host_lower == "localhost" || host_lower.ends_with(".local") {
        return true;
    }

    // Any IPv4/IPv6 literal is accepted for plaintext http. A bare address
    // already names one machine, which is how self-hosted inference servers
    // are reached: on the LAN (`10.15.15.53`), in a container network, or on a
    // cloud host with a public address. Restricting the answer to RFC 1918
    // ranges only forced those servers behind an extra https proxy.
    ip_addr_from_host(&host_lower).is_some()
}

/// Parse a URL host as an IP literal, tolerating brackets and an IPv6 zone id
/// (`[fe80::1%25eth0]` becomes `fe80::1`, which `IpAddr` cannot parse itself).
pub fn ip_addr_from_host(host: &str) -> Option<std::net::IpAddr> {
    let host = host.trim();
    let host = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    // `IpAddr` rejects zone ids, so compare on the address part only.
    #[expect(
        clippy::manual_ok_err,
        reason = "DNS hostnames are valid inputs but are explicitly not IP literals"
    )]
    match host.split('%').next()?.parse() {
        Ok(address) => Some(address),
        Err(_) => None, // DNS names and malformed literals are not IP addresses.
    }
}

fn normalize_provider_input(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn matrix_profiles_have_unique_ids_and_safe_metadata() {
        let mut ids = HashSet::new();
        for profile in openai_compatible_profiles() {
            assert!(
                ids.insert(profile.id),
                "duplicate provider profile id: {}",
                profile.id
            );
            assert!(is_safe_env_key_name(profile.api_key_env));
            assert!(is_safe_env_file_name(profile.env_file));
            assert_eq!(
                normalize_api_base(profile.api_base).as_deref(),
                Some(profile.api_base)
            );
        }
    }

    #[test]
    fn zai_login_identifies_coding_plan_subscription_key() {
        let provider = resolve_login_provider("zai").expect("Z.AI provider");
        assert_eq!(provider.auth_kind, LoginProviderAuthKind::ApiKey);
        assert_eq!(provider.menu_detail, "Coding Plan subscription API key");

        let LoginProviderTarget::OpenAiCompatible(profile) = provider.target else {
            panic!("Z.AI must use its OpenAI-compatible Coding Plan endpoint");
        };
        assert_eq!(profile.api_base, "https://api.z.ai/api/coding/paas/v4");
        assert_eq!(profile.setup_url, "https://docs.z.ai/devpack/quick-start");
    }

    #[test]
    fn orcarouter_login_identifies_openai_compatible_endpoint() {
        let provider = resolve_login_selection("orcarouter", &cli_login_providers())
            .expect("OrcaRouter CLI login provider");
        let LoginProviderTarget::OpenAiCompatible(profile) = provider.target else {
            panic!("OrcaRouter should use the OpenAI-compatible runtime");
        };

        assert_eq!(profile.id, "orcarouter");
        assert_eq!(profile.api_base, "https://api.orcarouter.ai/v1");
        assert_eq!(profile.api_key_env, "ORCAROUTER_API_KEY");
        assert!(profile.requires_api_key);
    }

    #[test]
    fn normalize_api_base_preserves_query_values_and_host_checks() {
        assert_eq!(
            normalize_api_base("https://example.com/proxy/v1/?prefix=a%2Fb/").as_deref(),
            Some("https://example.com/proxy/v1?prefix=a%2Fb/")
        );
        assert_eq!(
            normalize_api_base("http://example.com/v1?next=localhost/"),
            None
        );
    }

    #[test]
    fn normalize_api_base_accepts_private_http_hosts() {
        assert_eq!(
            normalize_api_base("http://192.168.1.25:8000/v1/").as_deref(),
            Some("http://192.168.1.25:8000/v1")
        );
        assert_eq!(
            normalize_api_base("http://10.0.0.8:11434/v1").as_deref(),
            Some("http://10.0.0.8:11434/v1")
        );
        assert_eq!(
            normalize_api_base("http://100.103.78.84:11434/v1").as_deref(),
            Some("http://100.103.78.84:11434/v1")
        );
        assert_eq!(
            normalize_api_base("http://hsv.local:11434/v1").as_deref(),
            Some("http://hsv.local:11434/v1")
        );
        assert_eq!(
            normalize_api_base("http://[fd00::1]:8080/v1").as_deref(),
            Some("http://[fd00::1]:8080/v1")
        );
    }

    #[test]
    fn normalize_api_base_accepts_any_ip_http_host() {
        // A bare IP names a single machine, so plaintext http is allowed even
        // when that address is public.
        assert_eq!(
            normalize_api_base("http://8.8.8.8/v1").as_deref(),
            Some("http://8.8.8.8/v1")
        );
        assert_eq!(
            normalize_api_base("http://203.0.113.10:8080/v1/").as_deref(),
            Some("http://203.0.113.10:8080/v1")
        );
        assert_eq!(
            normalize_api_base("http://[2001:db8::1]:8080/v1").as_deref(),
            Some("http://[2001:db8::1]:8080/v1")
        );
        // Named hosts still need a local name or https.
        assert_eq!(normalize_api_base("http://example.com/v1"), None);
        assert_eq!(
            normalize_api_base("https://example.com/v1").as_deref(),
            Some("https://example.com/v1")
        );
    }

    #[test]
    fn alibaba_coding_plan_uses_current_international_endpoint() {
        assert_eq!(
            ALIBABA_CODING_PLAN_PROFILE.api_base,
            "https://coding-intl.dashscope.aliyuncs.com/v1"
        );
    }

    #[test]
    fn resolve_login_provider_loose_matches_id_alias_and_display_name() {
        // id
        assert_eq!(
            resolve_login_provider_loose("anthropic-api").map(|d| d.id),
            Some("anthropic-api")
        );
        // alias
        assert_eq!(
            resolve_login_provider_loose("claude-api").map(|d| d.id),
            Some("anthropic-api")
        );
        // display name (the form LoginCompleted carries for API-key paste logins)
        assert_eq!(
            resolve_login_provider_loose("Anthropic API").map(|d| d.id),
            Some("anthropic-api")
        );
        // display name is matched case-insensitively
        assert_eq!(
            resolve_login_provider_loose("anthropic api").map(|d| d.id),
            Some("anthropic-api")
        );
        // unknown input stays unresolved
        assert_eq!(resolve_login_provider_loose("not-a-provider"), None);
    }

    #[test]
    fn resolve_login_provider_loose_resolves_every_descriptor_by_id_and_display_name() {
        // Guards the LoginCompleted attribution path: the TUI publishes either a
        // descriptor id (OAuth logins) or a display label (API-key paste logins),
        // and both must resolve so the post-login auth-change refresh is
        // attributed to the right provider instead of falling back to the
        // session's active provider.
        for descriptor in login_providers() {
            assert_eq!(
                resolve_login_provider_loose(descriptor.id).map(|d| d.id),
                Some(descriptor.id),
                "descriptor id {:?} should resolve",
                descriptor.id
            );
            assert_eq!(
                resolve_login_provider_loose(descriptor.display_name).map(|d| d.id),
                Some(descriptor.id),
                "display name {:?} (id {:?}) should resolve",
                descriptor.display_name,
                descriptor.id
            );
        }
    }

    #[test]
    fn muse_subscription_login_is_device_code_without_stealing_muse_alias() {
        let provider = resolve_login_provider("muse-subscription").expect("muse-subscription");
        assert_eq!(provider, MUSE_SUBSCRIPTION_LOGIN_PROVIDER);
        assert_eq!(provider.auth_kind, LoginProviderAuthKind::DeviceCode);
        assert_eq!(provider.display_name, "Muse subscription (experimental)");
        // The bare `muse` alias stays with pay-as-you-go meta-muse.
        assert_eq!(
            resolve_login_provider("muse").map(|provider| provider.id),
            Some("meta-muse")
        );
        assert_eq!(
            resolve_login_provider("muse-sub").map(|provider| provider.id),
            Some("muse-subscription")
        );
        let LoginProviderTarget::OpenAiCompatible(profile) = provider.target else {
            panic!("muse-subscription must share the OpenAiCompatible target");
        };
        assert_eq!(profile, MUSE_SUBSCRIPTION_PROFILE);
        // Coordinator pins this exact tuple for credential resolution.
        assert_eq!(profile.api_base, "https://api.meta.ai/v1");
        assert_eq!(profile.api_key_env, "JCODE_MUSE_SUBSCRIPTION_API_KEY");
        assert_eq!(profile.env_file, "muse-subscription.env");
        // STANDARD default; contributor is never auto-selected.
        assert_eq!(profile.default_model, Some("muse-spark-1.3"));
        assert!(openai_compatible_profiles().contains(&MUSE_SUBSCRIPTION_PROFILE));
        for providers in [
            cli_login_providers(),
            tui_login_providers(),
            server_bootstrap_login_providers(),
            auto_init_login_providers(),
            auth_status_login_providers(),
        ] {
            assert_eq!(
                resolve_login_selection("muse-subscription", &providers),
                Some(MUSE_SUBSCRIPTION_LOGIN_PROVIDER)
            );
        }
    }

    #[test]
    fn minimax_profile_uses_official_openai_compatible_configuration() {
        assert_eq!(MINIMAX_PROFILE.api_base, "https://api.minimax.io/v1");
        assert_eq!(MINIMAX_PROFILE.api_key_env, "MINIMAX_API_KEY");
    }

    #[test]
    fn novita_profile_and_login_are_available_on_all_surfaces() {
        assert_eq!(NOVITA_PROFILE.api_base, "https://api.novita.ai/openai");
        assert_eq!(NOVITA_PROFILE.api_key_env, "NOVITA_API_KEY");
        assert_eq!(NOVITA_PROFILE.env_file, "novita.env");
        assert_eq!(NOVITA_PROFILE.default_model, Some("zai-org/glm-5.3"));
        const { assert!(NOVITA_PROFILE.requires_api_key) };
        assert!(openai_compatible_profiles().contains(&NOVITA_PROFILE));
        for input in ["novita", "novita-ai", "novita.ai", " NOVITA "] {
            assert_eq!(resolve_login_provider(input), Some(NOVITA_LOGIN_PROVIDER));
        }
        assert_eq!(
            resolve_login_provider_loose("Novita AI"),
            Some(NOVITA_LOGIN_PROVIDER)
        );
        assert_eq!(
            NOVITA_LOGIN_PROVIDER.auth_kind,
            LoginProviderAuthKind::ApiKey
        );
        assert_eq!(
            NOVITA_LOGIN_PROVIDER.target,
            LoginProviderTarget::OpenAiCompatible(NOVITA_PROFILE)
        );
        for providers in [
            cli_login_providers(),
            tui_login_providers(),
            server_bootstrap_login_providers(),
            auto_init_login_providers(),
            auth_status_login_providers(),
        ] {
            assert_eq!(
                resolve_login_selection("novita", &providers),
                Some(NOVITA_LOGIN_PROVIDER)
            );
        }
    }

    #[test]
    fn bf16_profile_and_login_are_available_on_all_surfaces() {
        assert_eq!(BF16_PROFILE.id, "bf16");
        assert_eq!(BF16_PROFILE.display_name, "bf16.ai");
        assert_eq!(BF16_PROFILE.api_base, "https://api.bf16.ai/v1");
        assert_eq!(BF16_PROFILE.api_key_env, "BF16_API_KEY");
        assert_eq!(BF16_PROFILE.env_file, "bf16.env");
        assert_eq!(BF16_PROFILE.setup_url, "https://bf16.ai/docs/api-keys");
        assert_eq!(
            BF16_PROFILE.default_model,
            Some("deepseek/deepseek-v4.1-flash-uncensored")
        );
        const { assert!(BF16_PROFILE.requires_api_key) };
        assert!(openai_compatible_profiles().contains(&BF16_PROFILE));
        for input in ["bf16", "bf16.ai", "bf16-ai", " BF16 "] {
            assert_eq!(resolve_login_provider(input), Some(BF16_LOGIN_PROVIDER));
        }
        assert_eq!(
            resolve_login_provider_loose("bf16.ai"),
            Some(BF16_LOGIN_PROVIDER)
        );
        assert_eq!(BF16_LOGIN_PROVIDER.auth_kind, LoginProviderAuthKind::ApiKey);
        assert_eq!(
            BF16_LOGIN_PROVIDER.target,
            LoginProviderTarget::OpenAiCompatible(BF16_PROFILE)
        );
        for providers in [
            cli_login_providers(),
            tui_login_providers(),
            server_bootstrap_login_providers(),
            auto_init_login_providers(),
            auth_status_login_providers(),
        ] {
            assert_eq!(
                resolve_login_selection("bf16", &providers),
                Some(BF16_LOGIN_PROVIDER)
            );
        }
    }

    #[test]
    fn nvidia_nim_profile_uses_hosted_openai_compatible_configuration() {
        assert_eq!(
            NVIDIA_NIM_PROFILE.api_base,
            "https://integrate.api.nvidia.com/v1"
        );
        assert_eq!(NVIDIA_NIM_PROFILE.api_key_env, "NVIDIA_API_KEY");
        assert_eq!(NVIDIA_NIM_PROFILE.env_file, "nvidia-nim.env");
        assert_eq!(
            NVIDIA_NIM_PROFILE.default_model,
            Some("nvidia/llama-3.1-nemotron-ultra-253b-v1")
        );
        assert!(matches!(
            NVIDIA_NIM_LOGIN_PROVIDER.target,
            LoginProviderTarget::OpenAiCompatible(profile) if profile.id == "nvidia-nim"
        ));
    }

    #[test]
    fn cerebras_profile_uses_official_openai_compatible_configuration() {
        assert_eq!(CEREBRAS_PROFILE.id, "cerebras");
        assert_eq!(CEREBRAS_PROFILE.display_name, "Cerebras");
        assert_eq!(CEREBRAS_PROFILE.api_base, "https://api.cerebras.ai/v1");
        assert_eq!(CEREBRAS_PROFILE.api_key_env, "CEREBRAS_API_KEY");
        assert_eq!(CEREBRAS_PROFILE.env_file, "cerebras.env");
        assert_eq!(
            CEREBRAS_PROFILE.setup_url,
            "https://inference-docs.cerebras.ai/introduction"
        );
        assert_eq!(CEREBRAS_PROFILE.default_model, Some("gpt-oss-120b"));
        const { assert!(CEREBRAS_PROFILE.requires_api_key) };
        assert_eq!(
            CEREBRAS_LOGIN_PROVIDER.auth_kind,
            LoginProviderAuthKind::ApiKey
        );
        assert_eq!(
            CEREBRAS_LOGIN_PROVIDER.auth_state_key,
            LoginProviderAuthStateKey::OpenRouterLike
        );
        assert!(matches!(
            CEREBRAS_LOGIN_PROVIDER.target,
            LoginProviderTarget::OpenAiCompatible(profile) if profile.id == "cerebras"
        ));
    }

    #[test]
    fn belvedir_profile_uses_official_inference_router_configuration() {
        assert_eq!(BELVEDIR_PROFILE.id, "belvedir");
        assert_eq!(BELVEDIR_PROFILE.display_name, "Belvedir");
        assert_eq!(
            BELVEDIR_PROFILE.api_base,
            "https://platform.belvedir.ai/api/v1/route"
        );
        assert_eq!(BELVEDIR_PROFILE.api_key_env, "BELVEDIR_API_KEY");
        assert_eq!(BELVEDIR_PROFILE.env_file, "belvedir.env");
        assert_eq!(BELVEDIR_PROFILE.default_model, Some("auto"));
        const { assert!(BELVEDIR_PROFILE.requires_api_key) };

        let provider = resolve_login_provider("belvedir.ai").expect("Belvedir alias resolves");
        assert_eq!(provider.id, "belvedir");
        assert_eq!(
            provider.target,
            LoginProviderTarget::OpenAiCompatible(BELVEDIR_PROFILE)
        );
    }

    #[test]
    fn ollama_profile_is_local_openai_compatible_without_required_api_key() {
        assert_eq!(OLLAMA_PROFILE.id, "ollama");
        assert_eq!(OLLAMA_PROFILE.api_base, "http://localhost:11434/v1");
        assert_eq!(OLLAMA_PROFILE.api_key_env, "OLLAMA_API_KEY");
        assert_eq!(OLLAMA_PROFILE.env_file, "ollama.env");
        assert_eq!(
            OLLAMA_PROFILE.setup_url,
            "https://docs.ollama.com/api/openai-compatibility"
        );
        assert_eq!(OLLAMA_PROFILE.default_model, None);
        const {
            assert!(!OLLAMA_PROFILE.requires_api_key);
        }

        assert_eq!(
            OLLAMA_LOGIN_PROVIDER.auth_kind,
            LoginProviderAuthKind::Local
        );
        assert_eq!(OLLAMA_LOGIN_PROVIDER.auth_status_method, "local endpoint");
        assert!(matches!(
            OLLAMA_LOGIN_PROVIDER.target,
            LoginProviderTarget::OpenAiCompatible(profile) if profile.id == "ollama"
        ));
    }

    #[test]
    fn matrix_login_provider_aliases_resolve_to_canonical_ids() {
        assert_eq!(
            resolve_login_provider("subscription").map(|provider| provider.id),
            Some("jcode")
        );
        assert_eq!(
            resolve_login_provider("anthropic").map(|provider| provider.id),
            Some("claude")
        );
        assert_eq!(
            resolve_login_provider("opencodego").map(|provider| provider.id),
            Some("opencode-go")
        );
        assert_eq!(
            resolve_login_provider("z.ai").map(|provider| provider.id),
            Some("zai")
        );
        assert_eq!(
            resolve_login_provider("zhipu").map(|provider| provider.id),
            Some("zai")
        );
        assert_eq!(
            resolve_login_provider("kimi").map(|provider| provider.id),
            Some("kimi")
        );
        assert_eq!(
            resolve_login_provider("kimi-for-coding").map(|provider| provider.id),
            Some("kimi")
        );
        assert_eq!(
            resolve_login_provider("compat").map(|provider| provider.id),
            Some("openai-compatible")
        );
        assert_eq!(
            resolve_login_provider("aoai").map(|provider| provider.id),
            Some("azure")
        );
        assert_eq!(
            resolve_login_provider("cerberascode").map(|provider| provider.id),
            Some("cerebras")
        );
        assert_eq!(
            resolve_login_provider("bailian").map(|provider| provider.id),
            Some("alibaba-coding-plan")
        );
        assert_eq!(
            resolve_login_provider("302.ai").map(|provider| provider.id),
            Some("302ai")
        );
        assert_eq!(
            resolve_login_provider("hf").map(|provider| provider.id),
            Some("huggingface")
        );
        assert_eq!(
            resolve_login_provider("moonshot").map(|provider| provider.id),
            Some("moonshotai")
        );
        assert_eq!(
            resolve_login_provider("mistralai").map(|provider| provider.id),
            Some("mistral")
        );
        assert_eq!(
            resolve_login_provider("pplx").map(|provider| provider.id),
            Some("perplexity")
        );
        assert_eq!(
            resolve_login_provider("together").map(|provider| provider.id),
            Some("togetherai")
        );
        assert_eq!(
            resolve_login_provider("deep-infra").map(|provider| provider.id),
            Some("deepinfra")
        );
        assert_eq!(
            resolve_login_provider("fireworks.ai").map(|provider| provider.id),
            Some("fireworks")
        );
        assert_eq!(
            resolve_login_provider("minimax-ai").map(|provider| provider.id),
            Some("minimax")
        );
        assert_eq!(
            resolve_login_provider("grok").map(|provider| provider.id),
            Some("xai")
        );
        assert_eq!(
            resolve_login_provider("lm-studio").map(|provider| provider.id),
            Some("lmstudio")
        );
        assert_eq!(
            resolve_login_provider("gmail").map(|provider| provider.id),
            Some("google")
        );
    }

    #[test]
    fn matrix_login_provider_ids_and_aliases_are_unique() {
        let mut seen = HashSet::new();
        for provider in login_providers() {
            assert!(
                seen.insert(provider.id),
                "duplicate login provider identifier: {}",
                provider.id
            );
            for alias in provider.aliases {
                assert!(
                    seen.insert(*alias),
                    "duplicate login provider alias: {}",
                    alias
                );
            }
        }
    }

    #[test]
    fn matrix_tui_login_selection_supports_numbers_and_names() {
        let providers = tui_login_providers();
        assert_eq!(
            resolve_login_selection("1", &providers).map(|provider| provider.id),
            Some("auto-import")
        );
        assert_eq!(
            resolve_login_selection("2", &providers).map(|provider| provider.id),
            Some("claude")
        );
        // `anthropic-api` sits at 3 (between claude and openai), shifting the
        // rest of the list down one slot relative to the pre-May-2026 order.
        assert_eq!(
            resolve_login_selection("3", &providers).map(|provider| provider.id),
            Some("anthropic-api")
        );
        assert_eq!(
            resolve_login_selection("7", &providers).map(|provider| provider.id),
            Some("bedrock")
        );
        assert_eq!(
            resolve_login_selection("compat", &providers).map(|provider| provider.id),
            Some("openai-compatible")
        );
        assert!(resolve_login_selection("google", &providers).is_none());
    }

    #[test]
    fn matrix_cli_login_selection_preserves_existing_order() {
        let providers = cli_login_providers();
        assert_eq!(
            resolve_login_selection("1", &providers).map(|provider| provider.id),
            Some("auto-import")
        );
        // `anthropic-api` at 3 shifted everything after it down one slot.
        assert_eq!(
            resolve_login_selection("3", &providers).map(|provider| provider.id),
            Some("anthropic-api")
        );
        assert_eq!(
            resolve_login_selection("5", &providers).map(|provider| provider.id),
            Some("jcode")
        );
        assert_eq!(
            resolve_login_selection("6", &providers).map(|provider| provider.id),
            Some("copilot")
        );
        assert_eq!(
            resolve_login_selection("7", &providers).map(|provider| provider.id),
            Some("openrouter")
        );
        assert_eq!(
            resolve_login_selection("8", &providers).map(|provider| provider.id),
            Some("bedrock")
        );
        assert_eq!(
            resolve_login_selection("9", &providers).map(|provider| provider.id),
            Some("azure")
        );
        assert_eq!(
            resolve_login_selection("bedrock", &providers).map(|provider| provider.id),
            Some("bedrock")
        );
    }
}
