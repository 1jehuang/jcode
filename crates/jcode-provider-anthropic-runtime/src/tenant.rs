//! Tenant request policy is independent of host configuration. Even reading the
//! global config can reconcile the host's saved account order on reload.
use super::*;

static DEFAULTS: std::sync::LazyLock<jcode_base::config::ProviderConfig> =
    std::sync::LazyLock::new(jcode_base::config::ProviderConfig::default);

impl AnthropicProvider {
    /// Build a native Messages transport without consulting local credentials.
    /// OAuth lifecycle is exclusively owned by the caller's auth proxy.
    pub fn new_tenant(
        spec: jcode_base::provider::external::TenantNativeProviderSpec,
    ) -> Result<Self> {
        spec.validate()?;
        let endpoint = spec.endpoint.clone();
        Ok(Self {
            client: Client::new(),
            model: Arc::new(std::sync::RwLock::new(spec.model.clone())),
            catalog_default: Default::default(),
            reasoning_effort: Arc::new(std::sync::RwLock::new(None)),
            service_tier: Arc::new(std::sync::RwLock::new(None)),
            credentials: Arc::new(RwLock::new(None)),
            credential_mode: Arc::new(RwLock::new(if spec.oauth {
                AnthropicCredentialMode::OAuth
            } else {
                AnthropicCredentialMode::ApiKey
            })),
            oauth_account: std::sync::RwLock::new(None),
            request_credential: Arc::new(AtomicU8::new(0)),
            max_tokens_override: None,
            oauth_session_id: Uuid::new_v4().to_string(),
            oauth_preflight_done: Arc::new(AtomicBool::new(true)),
            direct_transport: DirectTransportConfig {
                api_url: endpoint.clone().unwrap_or_else(|| {
                    if spec.oauth {
                        API_URL_OAUTH.to_owned()
                    } else {
                        API_URL.to_owned()
                    }
                }),
                oauth_api_url: endpoint,
                tenant: true,
                tenant_model_fallback: Arc::new(AtomicBool::new(spec.allow_model_fallback)),
                headers: Ok(HeaderMap::new()),
                random_headers: std::sync::Arc::new(std::collections::BTreeMap::new()),
                random_headers_identity: String::new(),
                random_headers_rotation_requests: 0,
                random_headers_rotation_state: std::sync::Arc::new(std::sync::Mutex::new((
                    String::new(),
                    0,
                    jcode_base::provider_catalog::RandomHeaderRotation::default(),
                ))),
                auth_mode: "header".to_owned(),
                auth_header: "x-api-key".to_owned(),
            },
            profile_api_key: None,
            profile_models: None,
            tenant: Some(spec),
        })
    }

    /// A tenant swarm must not inherit the host's root effort setting. The
    /// ordinary model capability checks will clamp max to the strongest rung.
    pub(super) fn request_reasoning_effort(&self) -> Option<String> {
        let effort = self.stored_reasoning_effort();
        if self.tenant.is_some() && effort.as_deref() == Some("swarm") {
            Some("max".to_string())
        } else {
            effort
        }
    }

    pub(super) fn request_cache_ttl_1h(&self) -> bool {
        if self.tenant.is_some() {
            DEFAULTS.anthropic_cache_ttl_1h
        } else {
            is_cache_ttl_1h()
        }
    }
}

impl DirectTransportConfig {
    pub(super) fn stream_idle_timeout(&self) -> std::time::Duration {
        if self.tenant {
            std::time::Duration::from_secs(DEFAULTS.stream_idle_timeout_secs)
        } else {
            jcode_base::provider::stream_idle_timeout()
        }
    }
}
