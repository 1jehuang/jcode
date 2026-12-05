//! Host identity shared by Copilot login, credentials, catalogs and requests.
use super::{COPILOT_API_BASE, COPILOT_TOKEN_URL, GITHUB_ACCESS_TOKEN_URL, GITHUB_DEVICE_CODE_URL};
use anyhow::{Context, Result};

pub(super) const PUBLIC_GITHUB_HOST: &str = "github.com";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopilotEndpoints {
    pub host: String,
    pub device_code_url: String,
    pub access_token_url: String,
    pub token_url: String,
    pub github_api_base: String,
    pub api_base: String,
}

impl CopilotEndpoints {
    pub fn load() -> Result<Self> {
        Self::from_enterprise_url(
            crate::config::Config::load_strict()?
                .provider
                .copilot_enterprise_url
                .as_deref(),
        )
    }

    pub fn from_enterprise_url(enterprise_url: Option<&str>) -> Result<Self> {
        let Some(raw) = enterprise_url else {
            return Ok(Self {
                host: PUBLIC_GITHUB_HOST.into(),
                device_code_url: GITHUB_DEVICE_CODE_URL.into(),
                access_token_url: GITHUB_ACCESS_TOKEN_URL.into(),
                token_url: COPILOT_TOKEN_URL.into(),
                github_api_base: "https://api.github.com".into(),
                api_base: COPILOT_API_BASE.into(),
            });
        };
        let host = raw
            .strip_prefix("https://")
            .unwrap_or(raw)
            .trim_end_matches('/');
        anyhow::ensure!(
            !host.is_empty()
                && !host.chars().any(|c| c.is_whitespace() || c.is_control())
                && !host.contains(['/', '\\', '@', '?', '#', ':']),
            "Copilot enterprise URL must be an HTTPS hostname without a path or port"
        );
        let url = reqwest::Url::parse(&format!("https://{host}"))?;
        let host = url
            .host_str()
            .context("Missing Copilot enterprise hostname")?;
        anyhow::ensure!(
            host.contains('.') && matches!(url::Host::parse(host)?, url::Host::Domain(_)),
            "Copilot enterprise URL must be a DNS hostname"
        );
        let host = host.trim_end_matches('.');
        anyhow::ensure!(
            host.len() <= 253
                && host.split('.').all(|label| {
                    !label.is_empty()
                        && label.len() <= 63
                        && label.starts_with(|c: char| c.is_ascii_alphanumeric())
                        && label.ends_with(|c: char| c.is_ascii_alphanumeric())
                        && label
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || c == b'-')
                }),
            "Copilot enterprise URL must be a DNS hostname"
        );
        if host == PUBLIC_GITHUB_HOST {
            return Self::from_enterprise_url(None);
        }
        let github_base = format!("https://{host}");
        let github_api_base = if host.ends_with(".ghe.com") {
            format!("https://api.{host}")
        } else {
            format!("{github_base}/api/v3")
        };
        Ok(Self {
            host: host.into(),
            device_code_url: format!("{github_base}/login/device/code"),
            access_token_url: format!("{github_base}/login/oauth/access_token"),
            token_url: format!("{github_api_base}/copilot_internal/v2/token"),
            github_api_base,
            api_base: format!("https://copilot-api.{host}"),
        })
    }

    pub fn is_enterprise(&self) -> bool {
        self.host != PUBLIC_GITHUB_HOST
    }

    pub fn validation_key(&self) -> String {
        if self.is_enterprise() {
            format!("copilot:{}", self.host)
        } else {
            "copilot".into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_host_preserves_the_existing_endpoints() {
        let public = CopilotEndpoints::from_enterprise_url(None).unwrap();
        assert_eq!(public.token_url, COPILOT_TOKEN_URL);
        assert_eq!(public.api_base, COPILOT_API_BASE);
        for alias in ["github.com", "https://GITHUB.COM/", "github.com."] {
            assert_eq!(
                CopilotEndpoints::from_enterprise_url(Some(alias)).unwrap(),
                public
            );
        }
    }

    #[test]
    fn cloud_and_server_hosts_use_their_own_rest_api_origins() {
        let cloud =
            CopilotEndpoints::from_enterprise_url(Some("https://EXAMPLE.ghe.com/")).unwrap();
        assert_eq!(cloud.host, "example.ghe.com");
        assert_eq!(cloud.github_api_base, "https://api.example.ghe.com");
        assert_eq!(
            cloud.token_url,
            "https://api.example.ghe.com/copilot_internal/v2/token"
        );
        assert_eq!(cloud.api_base, "https://copilot-api.example.ghe.com");
        assert_eq!(
            cloud.device_code_url,
            "https://example.ghe.com/login/device/code"
        );
        let server = CopilotEndpoints::from_enterprise_url(Some("github.example.test")).unwrap();
        assert_eq!(server.github_api_base, "https://github.example.test/api/v3");
    }

    #[test]
    fn malformed_or_unsafe_endpoint_configuration_fails_closed() {
        for host in [
            "",
            "...",
            "example..test",
            "-bad.example",
            "bad-.example",
            "https://example.ghe.com/path",
            "http://example.ghe.com",
            "user@example.ghe.com",
            "example.ghe.com:443",
            "example.ghe.com?x=1",
            "example.ghe.com#x",
            "example.ghe.com\n",
            "127.0.0.1",
            "[::1]",
        ] {
            assert!(
                CopilotEndpoints::from_enterprise_url(Some(host)).is_err(),
                "{host:?}"
            );
        }
    }
}
