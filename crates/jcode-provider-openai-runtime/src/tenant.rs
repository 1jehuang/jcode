//! Tenant-local construction of the real Responses runtime.
//!
//! No constructor or request path here consults saved accounts, environment
//! credentials, catalog caches, or refresh tokens. The auth proxy owns refresh.
use super::*;
use jcode_base::provider::external::TenantNativeProviderSpec;

#[derive(Clone)]
pub struct TenantOpenAIProvider {
    spec: TenantNativeProviderSpec,
    endpoint: String,
    client: Client,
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
        OpenAIProvider::build_response_request(
            &self.spec.model,
            system.to_owned(),
            input,
            &api_tools,
            self.spec.oauth,
            None,
            None,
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
        let credentials = Arc::new(RwLock::new(CodexCredentials {
            access_token: self.spec.access_token.clone(),
            refresh_token: String::new(),
            // The native runtime uses presence of id_token as its OAuth route
            // discriminator. Never invent a refresh token or read one from disk.
            id_token: self.spec.oauth.then(String::new),
            account_id: self.spec.account_id.clone(),
            expires_at: None,
        }));
        let endpoint = self.endpoint.clone();
        let client = self.client.clone();
        let (tx, rx) = mpsc::channel(100);
        tokio::spawn(async move {
            let result = openai_stream_runtime::stream_response_explicit(
                client,
                credentials,
                None,
                &request,
                "tenant native HTTPS".to_string(),
                tx.clone(),
                Some(&endpoint),
            )
            .await;
            if let Err(error) = result {
                let _ = tx.send(Err(anyhow::anyhow!("{error:?}"))).await;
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
}

#[cfg(test)]
#[path = "tenant_tests.rs"]
mod tests;
