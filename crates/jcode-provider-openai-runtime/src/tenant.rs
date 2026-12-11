//! Tenant-local construction of the real Responses runtime.
//!
//! No constructor or request path here consults saved accounts, environment
//! credentials, catalog caches, or refresh tokens. The auth proxy owns refresh.
use super::*;
use jcode_base::provider::external::TenantNativeProviderSpec;

pub struct TenantOpenAIProvider {
    spec: TenantNativeProviderSpec,
    endpoint: String,
    client: Client,
    reasoning_effort: StdRwLock<Option<String>>,
}

impl Clone for TenantOpenAIProvider {
    fn clone(&self) -> Self {
        Self {
            spec: self.spec.clone(),
            endpoint: self.endpoint.clone(),
            client: self.client.clone(),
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
            spec,
            endpoint,
            client: Client::new(),
            reasoning_effort: StdRwLock::new(None),
        })
    }

    fn request(&self, messages: &[ChatMessage], tools: &[ToolDefinition], system: &str) -> Value {
        let mut input = build_responses_input(messages);
        insert_additional_tools(&mut input, messages, tools);
        let hosted = native_web_search::hosted_tools_with_config(
            &jcode_base::config::WebSearchConfig::default(),
            &self.spec.model,
            self.endpoint.starts_with("https://api.openai.com/") || self.spec.oauth,
            tools,
        );
        if hosted.is_empty() {
            native_web_search::downgrade_web_search_calls(&mut input);
        }
        let local = native_web_search::without_local_websearch(tools, &hosted);
        let mut api_tools = build_tools(&local);
        api_tools.extend(hosted);
        let effort = self.reasoning_effort();
        // Swarm is a UI sentinel, never a provider wire value. Resolve against
        // this model's pure ladder, not host config or a local catalog cache.
        let wire_effort = effort.as_deref().map(|effort| {
            if effort == "swarm" {
                self.available_efforts()
                    .into_iter()
                    .rev()
                    .find(|effort| *effort != "swarm")
                    .unwrap_or("high")
                    .to_owned()
            } else {
                effort.to_owned()
            }
        });
        OpenAIProvider::build_response_request(
            &self.spec.model,
            system.to_owned(),
            input,
            &api_tools,
            self.spec.oauth,
            None,
            wire_effort.as_deref(),
            None,
            None,
            None,
            None,
        )
    }
}

#[async_trait]
impl Provider for TenantOpenAIProvider {
    async fn complete(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolDefinition],
        system: &str,
        _resume: Option<&str>,
    ) -> Result<EventStream> {
        let request = self.request(messages, tools, system);
        let credentials = Arc::new(RwLock::new(
            CodexCredentials {
                access_token: self.spec.access_token.clone(),
                refresh_token: String::new(),
                // The native runtime uses presence of id_token as its OAuth route
                // discriminator. Never invent a refresh token or read one from disk.
                id_token: self.spec.oauth.then(String::new),
                account_id: self.spec.account_id.clone(),
                expires_at: None,
            }
            .into(),
        ));
        let credential_mode = if self.spec.oauth {
            OpenAICredentialMode::OAuth
        } else {
            OpenAICredentialMode::ApiKey
        };
        let endpoint = self.endpoint.clone();
        let client = self.client.clone();
        let (tx, rx) = mpsc::channel(100);
        tokio::spawn(async move {
            let result = openai_stream_runtime::stream_response_explicit(
                client,
                credentials,
                (credential_mode, jcode_provider_core::AccountScope::Legacy),
                &request,
                "tenant native HTTPS".to_string(),
                tx.clone(),
                Some(&endpoint),
            )
            .await;
            if let Err(error) = result {
                let error = match error {
                    OpenAIStreamFailure::Other(error)
                    | OpenAIStreamFailure::FallbackToHttps(error) => error,
                    OpenAIStreamFailure::OpaqueWsRejection => {
                        anyhow::anyhow!("opaque tenant OpenAI response rejection")
                    }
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
        self.spec.model.clone()
    }
    fn reasoning_effort(&self) -> Option<String> {
        self.reasoning_effort
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .or_else(|| OpenAIProvider::default_reasoning_effort_for_model(&self.spec.model))
    }
    fn set_reasoning_effort(&self, effort: &str) -> Result<()> {
        let effort = effort.trim().to_ascii_lowercase();
        let selected = if effort.is_empty() {
            None
        } else {
            anyhow::ensure!(
                self.available_efforts().contains(&effort.as_str()),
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
        let model = jcode_provider_core::model_id::canonical(&self.spec.model);
        if jcode_provider_core::is_openai_api_only_pro_model(&model) {
            if model.starts_with("gpt-5-pro") {
                vec!["high", "swarm"]
            } else {
                vec!["medium", "high", "xhigh", "swarm"]
            }
        } else {
            jcode_provider_core::inferred_reasoning_efforts(Some("openai"), Some(&model))
        }
    }
    fn supports_image_input(&self) -> bool {
        true
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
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
