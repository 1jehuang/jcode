//! Tenant-local construction of the real Responses runtime.
//!
//! No constructor or request path here consults saved accounts, environment
//! credentials, catalog caches, or refresh tokens. The auth proxy owns refresh.
use super::*;
use jcode_base::provider::external::{TenantNativeFallbacks, TenantNativeProviderSpec};

pub struct TenantOpenAIProvider {
    spec: TenantNativeProviderSpec,
    endpoint: String,
    client: Client,
    cache_key: StdRwLock<Option<String>>,
    reasoning_effort: StdRwLock<Option<String>>,
    // A standalone transport still owns its own plan override. Only an
    // explicit turn binding in spec permits reusing a reasoning repair.
    fallbacks: Arc<StdRwLock<TenantNativeFallbacks>>,
}

/// Models tried, in order, when a ChatGPT account's plan rejects the requested
/// model ("not supported when using Codex with a ChatGPT account"). Lower
/// plans lack the newest flagship but still serve older generations.
const CHATGPT_PLAN_FALLBACK_MODELS: &[&str] = &[
    jcode_provider_core::DEFAULT_OPENAI_MODEL,
    jcode_provider_core::models::CHATGPT_PLAN_ALTERNATIVE,
    "gpt-5.6-sol",
    "gpt-5.6-terra",
    "gpt-5.6-luna",
    "gpt-5.5",
];

/// Whether an upstream error says the ChatGPT plan cannot use this model.
pub(crate) fn is_chatgpt_plan_model_rejection(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    jcode_provider_core::recovery::turn_stop_lowercase(&lower).is_none()
        && !jcode_base::provider::is_transient_model_access_message(&lower)
        && (lower.contains("not supported when using codex with a chatgpt account")
            || lower.contains("model_not_in_account")
            || lower.contains("model_not_in_accessible_catalog"))
}

impl Clone for TenantOpenAIProvider {
    fn clone(&self) -> Self {
        Self {
            spec: self.spec.clone(),
            fallbacks: Arc::clone(&self.fallbacks),
            endpoint: self.endpoint.clone(),
            client: self.client.clone(),
            cache_key: StdRwLock::new(
                self.cache_key
                    .read()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone(),
            ),
            reasoning_effort: StdRwLock::new(
                self.reasoning_effort
                    .read()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone(),
            ),
        }
    }
}

impl TenantOpenAIProvider {
    pub fn new(mut spec: TenantNativeProviderSpec) -> Result<Self> {
        spec.validate()?;
        anyhow::ensure!(
            !spec.model.trim().is_empty(),
            "tenant OpenAI model is empty"
        );
        anyhow::ensure!(
            !is_chatgpt_web_model(&spec.model),
            "browser-backed models are not tenant-native API models"
        );
        if spec.oauth && spec.account_id.is_none() {
            spec.account_id = jcode_base::auth::codex::extract_account_id(&spec.access_token);
        }
        let endpoint = spec.endpoint.clone().unwrap_or_else(|| {
            if spec.oauth {
                format!("{CHATGPT_API_BASE}/{RESPONSES_PATH}")
            } else {
                "https://api.openai.com/v1/responses".to_string()
            }
        });
        let url = reqwest::Url::parse(&endpoint).context("invalid tenant OpenAI endpoint")?;
        anyhow::ensure!(
            matches!(url.scheme(), "http" | "https"),
            "tenant endpoint must use HTTP(S)"
        );
        Ok(Self {
            fallbacks: spec.fallbacks.clone().unwrap_or_default(),
            spec,
            endpoint,
            client: Client::new(),
            cache_key: StdRwLock::new(None),
            reasoning_effort: StdRwLock::new(None),
        })
    }

    fn current_model(&self) -> String {
        if self.spec.oauth
            && self.spec.allow_model_fallback
            && let Some(model) = self
                .fallbacks
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .plan_model
            && CHATGPT_PLAN_FALLBACK_MODELS.contains(&model)
        {
            return model.to_owned();
        }
        self.spec.model.clone()
    }

    fn efforts_for_model(model: &str) -> Vec<&'static str> {
        let model = jcode_provider_core::model_id::canonical(model);
        jcode_provider_core::reasoning::openai_model_efforts(&model, None)
    }

    fn effort_for_model(&self, model: &str) -> Option<String> {
        self.reasoning_effort
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .filter(|effort| Self::efforts_for_model(model).contains(&effort.as_str()))
            .or_else(|| OpenAIProvider::default_reasoning_effort_for_model(model))
    }

    #[cfg(test)]
    fn request(&self, messages: &[ChatMessage], tools: &[ToolDefinition], system: &str) -> Value {
        self.request_for(&self.current_model(), messages, tools, system)
            .0
    }

    fn request_for(
        &self,
        model: &str,
        messages: &[ChatMessage],
        tools: &[ToolDefinition],
        system: &str,
    ) -> (Value, Option<persistent_reasoning::Fallback>) {
        let hosted = native_web_search::hosted_tools_with_config(
            &jcode_base::config::WebSearchConfig::default(),
            model,
            self.endpoint.starts_with("https://api.openai.com/") || self.spec.oauth,
            tools,
        );
        let effort = self.effort_for_model(model);
        let input = OpenAIProvider::response_input(
            messages,
            tools,
            hosted.is_empty(),
            !self.spec.oauth && persistent_reasoning::supported(model, effort.as_deref()),
        );
        let local = native_web_search::without_local_websearch(tools, &hosted);
        let mut api_tools = build_tools(&local);
        api_tools.extend(hosted);
        // Swarm is a UI sentinel, never a provider wire value. Resolve against
        // this model's pure ladder, not host config or a local catalog cache.
        let wire_effort = effort.as_deref().map(|effort| {
            if effort == "swarm" {
                Self::efforts_for_model(model)
                    .into_iter()
                    .rev()
                    .find(|effort| !matches!(*effort, "swarm" | "persistent"))
                    .unwrap_or("high")
                    .to_owned()
            } else {
                effort.to_owned()
            }
        });
        let request = OpenAIProvider::build_response_request(
            model,
            system.to_owned(),
            input,
            &api_tools,
            self.spec.oauth,
            None,
            wire_effort.as_deref(),
            None,
            self.cache_key
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .as_deref(),
            None,
            None,
        );
        let (mut request, mut fallback) = persistent_reasoning::finish_request(
            request,
            messages,
            &api_tools,
            wire_effort.as_deref(),
        );
        // Rebuild the repair from this round's history, never reuse a wire
        // payload, extend the deadline or change the user's preferred effort.
        if model == self.spec.model
            && self.spec.fallbacks.is_some()
            && self
                .fallbacks
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .persistent_at_max
            && let Some(repair) = fallback.take()
        {
            repair.apply(&mut request);
        }
        (request, fallback)
    }
}

#[async_trait]
impl Provider for TenantOpenAIProvider {
    fn set_session_id(&self, session_id: &str) {
        *self.cache_key.write().unwrap_or_else(|p| p.into_inner()) =
            (!session_id.is_empty()).then(|| session_id.to_owned());
    }

    async fn complete(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolDefinition],
        system: &str,
        _resume: Option<&str>,
    ) -> Result<EventStream> {
        let (mut request, mut persistent_fallback) =
            self.request_for(&self.current_model(), messages, tools, system);
        let video = video::Turn::attach(&mut request, messages, self.spec.oauth, true)?;
        let first_model = openai_request_model(&request);
        // An account failover preference is not permission to switch models.
        let retry_inputs = (video.is_none() && self.spec.oauth && self.spec.allow_model_fallback)
            .then(|| {
                (
                    self.clone(),
                    messages.to_vec(),
                    tools.to_vec(),
                    system.to_owned(),
                )
            });
        let credentials = Arc::new(RwLock::new(CachedCredentials::from(CodexCredentials {
            access_token: self.spec.access_token.clone(),
            refresh_token: String::new(),
            // The native runtime uses presence of id_token as its OAuth route
            // discriminator. Never invent a refresh token or read one from disk.
            id_token: self.spec.oauth.then(String::new),
            account_id: self.spec.account_id.clone(),
            expires_at: None,
        })));
        let credential_mode = if self.spec.oauth {
            OpenAICredentialMode::OAuth
        } else {
            OpenAICredentialMode::ApiKey
        };
        let endpoint = self.endpoint.clone();
        let fallbacks = self.fallbacks.clone();
        let client = self.client.clone();
        let (tx, rx) = mpsc::channel(100);
        tokio::spawn(async move {
            let mut request = request;
            let mut tried = vec![first_model];
            let mut plan_model = None;
            let result = loop {
                let result = openai_stream_runtime::stream_response_explicit(
                    credential_mode,
                    client.clone(),
                    Arc::clone(&credentials),
                    jcode_provider_core::AccountScope::Legacy,
                    &request,
                    "tenant native HTTPS".to_string(),
                    tx.clone(),
                    Some(openai_stream_runtime::TenantHttp {
                        endpoint: &endpoint,
                        fallbacks: &fallbacks,
                        plan_model,
                    }),
                    video.as_ref(),
                    persistent_fallback.take(),
                )
                .await;
                let Some((provider, messages, tools, system)) = &retry_inputs else {
                    break result;
                };
                if !matches!(result, Err(OpenAIStreamFailure::TenantPlanRejected(_))) {
                    break result;
                }
                let Some(next) = CHATGPT_PLAN_FALLBACK_MODELS
                    .iter()
                    .find(|m| !tried.iter().any(|t| t.eq_ignore_ascii_case(m)))
                else {
                    break result;
                };
                let Some(rejected_model) = tried.last() else {
                    // Never attempt a plan fallback without a known rejected model.
                    break result;
                };
                let detail = format!(
                    "{rejected_model} is not available on this ChatGPT plan, trying {next}"
                );
                if tx
                    .send(Ok(StreamEvent::StatusDetail { detail }))
                    .await
                    .is_err()
                {
                    return;
                }
                tried.push((*next).to_owned());
                plan_model = Some(*next);
                request = provider.request_for(next, messages, tools, system).0;
            };
            if let Err(error) = result {
                let error = match error {
                    OpenAIStreamFailure::TenantPlanRejected(_) => {
                        anyhow::Error::new(jcode_provider_core::models::ChatGptModelUnavailable)
                    }
                    other => other.into_error(),
                };
                // A failed final send means the caller dropped its stream. There is
                // no remaining consumer, and logging the provider error here may leak credentials.
                drop(tx.send(Err(error)).await);
            }
        });
        Ok(Box::pin(ReceiverStream::new(rx)))
    }
    fn credential_mode(&self) -> jcode_provider_core::CredentialMode {
        if self.spec.oauth {
            jcode_provider_core::CredentialMode::OAuth
        } else {
            jcode_provider_core::CredentialMode::ApiKey
        }
    }
    fn active_resolved_credential(&self) -> Option<jcode_provider_core::ResolvedCredential> {
        Some(if self.spec.oauth {
            jcode_provider_core::ResolvedCredential::Oauth
        } else {
            jcode_provider_core::ResolvedCredential::ApiKey
        })
    }
    fn name(&self) -> &str {
        "openai"
    }
    fn model(&self) -> String {
        self.current_model()
    }
    fn supports_video_input(&self) -> bool {
        jcode_base::message::video::astra(&self.current_model())
    }
    fn reasoning_effort(&self) -> Option<String> {
        self.effort_for_model(&self.current_model())
    }
    fn set_reasoning_effort(&self, effort: &str) -> Result<()> {
        let effort = effort.trim().to_ascii_lowercase();
        let selected = if effort.is_empty() {
            None
        } else {
            anyhow::ensure!(
                // A remembered plan model must accept the original setting
                // just as the first round did. effort_for_model translates it.
                self.available_efforts().contains(&effort.as_str())
                    || (self.spec.fallbacks.is_some()
                        && Self::efforts_for_model(&self.spec.model).contains(&effort.as_str())),
                "unsupported tenant OpenAI reasoning effort"
            );
            Some(effort)
        };
        *self
            .reasoning_effort
            .write()
            .unwrap_or_else(|p| p.into_inner()) = selected;
        Ok(())
    }
    fn available_efforts(&self) -> Vec<&'static str> {
        Self::efforts_for_model(&self.current_model())
    }
    fn supports_image_input(&self) -> bool {
        true
    }
    fn fork(&self) -> Arc<dyn Provider> {
        let mut fork = self.clone();
        fork.spec.fallbacks = None;
        fork.fallbacks = Default::default();
        Arc::new(fork)
    }
}

#[cfg(test)]
mod endpoint_tests {
    use super::*;

    #[test]
    fn tenant_native_oauth_and_api_key_use_distinct_responses_endpoints() {
        for (oauth, expected) in [
            (true, "https://chatgpt.com/backend-api/codex/responses"),
            (false, "https://api.openai.com/v1/responses"),
        ] {
            let provider = TenantOpenAIProvider::new(TenantNativeProviderSpec {
                model: "gpt-future-arbitrary-model".into(),
                allow_model_fallback: false,
                fallbacks: Default::default(),
                access_token: "tenant-secret".into(),
                oauth,
                account_id: None,
                endpoint: None,
            })
            .unwrap();
            assert_eq!(provider.endpoint, expected);
            assert_eq!(provider.model(), "gpt-future-arbitrary-model");
            assert_eq!(
                provider.credential_mode(),
                if oauth {
                    jcode_provider_core::CredentialMode::OAuth
                } else {
                    jcode_provider_core::CredentialMode::ApiKey
                }
            );
        }
    }

    #[test]
    fn tenant_reasoning_settings_reach_native_builder_and_fork_independently() {
        let provider = TenantOpenAIProvider::new(TenantNativeProviderSpec {
            model: "gpt-future-reasoning-model".into(),
            allow_model_fallback: false,
            fallbacks: Default::default(),
            access_token: "tenant-secret".into(),
            oauth: false,
            account_id: None,
            endpoint: None,
        })
        .unwrap();
        provider.set_reasoning_effort(" HIGH ").unwrap();
        let request = provider.request(&[], &[], "");
        assert_eq!(
            request["reasoning"],
            serde_json::json!({"effort":"high","summary":"auto"})
        );
        let fork = provider.fork();
        fork.set_reasoning_effort("low").unwrap();
        assert_eq!(provider.reasoning_effort().as_deref(), Some("high"));
        assert_eq!(fork.reasoning_effort().as_deref(), Some("low"));
        provider.set_reasoning_effort("swarm").unwrap();
        assert_eq!(provider.request(&[], &[], "")["reasoning"]["effort"], "max");
        assert!(provider.set_reasoning_effort("invented-effort").is_err());
        provider.set_reasoning_effort("").unwrap();
        assert!(provider.request(&[], &[], "").get("reasoning").is_none());
    }
}

#[cfg(test)]
#[path = "tenant_tests.rs"]
mod tests;

#[cfg(test)]
mod chatgpt_plan_fallback_tests {
    use super::*;

    #[test]
    fn detects_plan_rejection_and_chain_starts_at_default() {
        assert!(is_chatgpt_plan_model_rejection(
            "502: OpenAI API error 400 Bad Request: {\"detail\":\"The 'gpt-6.1-sol' model is not supported when using Codex with a ChatGPT account.\"}"
        ));
        assert!(!is_chatgpt_plan_model_rejection("429 Too Many Requests"));
        assert!(!is_chatgpt_plan_model_rejection(
            "hosted turn outcome unknown: model_not_in_account"
        ));
        assert_eq!(
            CHATGPT_PLAN_FALLBACK_MODELS[0],
            jcode_provider_core::DEFAULT_OPENAI_MODEL
        );
    }
}
