use anyhow::Result;
use reqwest::header::HeaderName;

#[derive(Debug, Clone)]
pub(crate) enum ProviderAuth {
    ConfiguredHeaders {
        auth: Box<ProviderAuth>,
        headers: reqwest::header::HeaderMap,
    },
    AuthorizationBearer {
        token: String,
        label: String,
    },
    HeaderValue {
        header_name: HeaderName,
        value: String,
        label: String,
    },
    AzureEntra {
        label: String,
    },
    /// Grok Build subscription: the Grok CLI OIDC session from
    /// `~/.grok/auth.json`, resolved (and refreshed when expired) per request,
    /// plus the Grok CLI identity headers the chat proxy requires.
    GrokCli {
        label: String,
    },
    None {
        label: String,
    },
}

impl ProviderAuth {
    pub(crate) async fn apply(
        &self,
        req: reqwest::RequestBuilder,
    ) -> Result<reqwest::RequestBuilder> {
        match self {
            Self::ConfiguredHeaders { auth, headers } => {
                Box::pin(auth.apply(req.headers(headers.clone()))).await
            }
            Self::AuthorizationBearer { token, .. } => Ok(req.bearer_auth(token)),
            Self::HeaderValue {
                header_name, value, ..
            } => Ok(req.header(header_name, value)),
            Self::AzureEntra { .. } => {
                let token = jcode_base::auth::azure::get_bearer_token().await?;
                Ok(req.bearer_auth(token))
            }
            Self::GrokCli { .. } => {
                let token = jcode_base::auth::grok_build::bearer_token(false).await?;
                let mut req = req.bearer_auth(token);
                for (name, value) in jcode_base::auth::grok_build::chat_proxy_identity_headers() {
                    req = req.header(name, value);
                }
                Ok(req)
            }
            Self::None { .. } => Ok(req),
        }
    }

    pub(crate) fn label(&self) -> &str {
        match self {
            Self::ConfiguredHeaders { auth, .. } => auth.label(),
            Self::AuthorizationBearer { label, .. } => label,
            Self::HeaderValue { label, .. } => label,
            Self::AzureEntra { label } => label,
            Self::GrokCli { label } => label,
            Self::None { label } => label,
        }
    }
}
