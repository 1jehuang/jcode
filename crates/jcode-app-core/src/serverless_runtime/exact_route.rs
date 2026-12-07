//! Exact routes are per-provider state. Only account health is shared between forks.
use super::*;
use jcode_provider_core::{ModelRouteApiMethod, VaultAccountRoute, VaultRoutingManifest};

#[derive(Clone, Debug)]
pub(super) struct ExactRoute {
    pub model: String,
    pub label: Option<String>,
    pub oauth: Option<bool>,
}

impl ExactRoute {
    pub fn parse(provider: &str, model: &str, method: Option<&str>) -> Result<Self> {
        let model = model.trim();
        anyhow::ensure!(
            !model.is_empty() && !model.chars().any(char::is_control),
            "invalid exact model"
        );
        if let Some((prefix, _)) = model.split_once(':') {
            anyhow::ensure!(
                !prefix.contains('@') || jcode_provider_core::oauth_account_label(prefix).is_some(),
                "invalid exact route account label"
            );
        }
        let (model, embedded) = match model.split_once(':') {
            Some((prefix, model))
                if !matches!(
                    ModelRouteApiMethod::parse(prefix),
                    ModelRouteApiMethod::Other(_)
                ) =>
            {
                (model, Some(prefix))
            }
            _ => (model, None),
        };
        let method = method.or(embedded);
        if let (Some(a), Some(b)) = (method, embedded) {
            anyhow::ensure!(
                ModelRouteApiMethod::parse(a) == ModelRouteApiMethod::parse(b)
                    && jcode_provider_core::oauth_account_label(a)
                        == jcode_provider_core::oauth_account_label(b),
                "conflicting exact route methods"
            );
        }
        let oauth = match method.map(ModelRouteApiMethod::parse) {
            None => None,
            Some(ModelRouteApiMethod::ClaudeOAuth) if provider == "anthropic" => Some(true),
            Some(ModelRouteApiMethod::AnthropicApiKey) if provider == "anthropic" => Some(false),
            Some(ModelRouteApiMethod::OpenAIOAuth) if provider == "openai" => Some(true),
            Some(ModelRouteApiMethod::OpenAIApiKey) if provider == "openai" => Some(false),
            _ => anyhow::bail!("exact route method is incompatible with provider `{provider}`"),
        };
        anyhow::ensure!(!model.is_empty(), "empty exact upstream model");
        Ok(Self {
            model: model.to_string(),
            label: method
                .and_then(jcode_provider_core::oauth_account_label)
                .map(str::to_string),
            oauth,
        })
    }

    pub fn account<'a>(
        &self,
        provider: &str,
        manifest: &'a VaultRoutingManifest,
    ) -> Result<&'a VaultAccountRoute> {
        self.account_with_health(provider, manifest, true)
    }

    pub fn account_with_health<'a>(
        &self,
        provider: &str,
        manifest: &'a VaultRoutingManifest,
        check_health: bool,
    ) -> Result<&'a VaultAccountRoute> {
        anyhow::ensure!(
            manifest.version == jcode_provider_core::VAULT_ROUTING_MANIFEST_VERSION,
            "unsupported exact routing manifest version"
        );
        let key = self.label.as_ref().map(|label| {
            format!(
                "{}:{label}",
                if provider == "anthropic" {
                    "claude"
                } else {
                    "openai"
                }
            )
        });
        let eligible = |route: &&VaultAccountRoute| {
            route.provider == provider
                && match &key {
                    Some(key) => &route.account_key == key,
                    None => match self.oauth {
                        Some(false) => route.account_key == format!("{provider}-api"),
                        Some(true) => {
                            let prefix = if provider == "anthropic" {
                                "claude"
                            } else {
                                "openai"
                            };
                            route.account_key == prefix
                                || route.account_key.starts_with(&format!("{prefix}:"))
                        }
                        None => route.slot == provider,
                    },
                }
        };
        let primary = key
            .is_none()
            .then(|| {
                manifest
                    .routes
                    .iter()
                    .filter(eligible)
                    .find(|route| route.slot == provider)
            })
            .flatten();
        let mut routes = manifest
            .routes
            .iter()
            .filter(eligible)
            .filter(|route| primary.is_none_or(|primary| std::ptr::eq(*route, primary)));
        let route = routes.next().ok_or_else(|| {
            anyhow::anyhow!("selected serverless account is not in the uploaded vault")
        })?;
        anyhow::ensure!(
            routes.next().is_none()
                && !route.slot.is_empty()
                && manifest
                    .routes
                    .iter()
                    .filter(|candidate| candidate.provider == provider
                        && candidate.account_key == route.account_key)
                    .count()
                    == 1
                && manifest
                    .routes
                    .iter()
                    .filter(|candidate| candidate.slot == route.slot)
                    .count()
                    == 1,
            "ambiguous exact route account"
        );
        if check_health {
            anyhow::ensure!(
                !route.known_exhausted,
                "selected serverless account has exhausted its usage quota"
            );
            anyhow::ensure!(
                route
                    .unavailable_until_unix_ms
                    .is_none_or(|until| until <= routing::now_unix_ms()),
                "selected serverless account is cooling down"
            );
        }
        Ok(route)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> VaultRoutingManifest {
        VaultRoutingManifest {
            routes: vec![
                VaultAccountRoute {
                    slot: "anthropic".into(),
                    provider: "anthropic".into(),
                    account_key: "anthropic-api".into(),
                    ..Default::default()
                },
                VaultAccountRoute {
                    slot: "anthropic#4".into(),
                    provider: "anthropic".into(),
                    account_key: "claude:Personal".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn exact_auth_mode_never_swaps_api_and_oauth() {
        let manifest = manifest();
        let oauth = ExactRoute::parse("anthropic", "claude-future", Some("claude-oauth")).unwrap();
        assert_eq!(
            oauth.account("anthropic", &manifest).unwrap().slot,
            "anthropic#4"
        );
        let api =
            ExactRoute::parse("anthropic", "claude-future", Some("anthropic-api-key")).unwrap();
        assert_eq!(
            api.account("anthropic", &manifest).unwrap().slot,
            "anthropic"
        );
    }

    #[test]
    fn exact_account_labels_are_case_sensitive_and_manual_is_allowed() {
        let manifest = manifest();
        let exact =
            ExactRoute::parse("anthropic", "claude-oauth@Personal:claude-future", None).unwrap();
        assert_eq!(
            exact.account("anthropic", &manifest).unwrap().slot,
            "anthropic#4"
        );
        let wrong_case =
            ExactRoute::parse("anthropic", "claude-future", Some("claude-oauth@personal")).unwrap();
        assert!(wrong_case.account("anthropic", &manifest).is_err());
    }

    #[test]
    fn exact_rejects_ambiguous_exhausted_and_missing_pins() {
        let exact =
            ExactRoute::parse("anthropic", "claude-future", Some("claude-oauth@Personal")).unwrap();
        let mut manifest = manifest();
        manifest.routes[1].known_exhausted = true;
        assert!(exact.account("anthropic", &manifest).is_err());
        manifest.routes[1].known_exhausted = false;
        manifest.routes.push(manifest.routes[1].clone());
        assert!(exact.account("anthropic", &manifest).is_err());
        manifest.routes.truncate(1);
        assert!(exact.account("anthropic", &manifest).is_err());
    }

    #[test]
    fn exact_rejects_cross_provider_and_conflicting_methods() {
        for method in [
            "openai-oauth",
            "openai-api-key",
            "claude-oauth@",
            "claude-oauth@a@b",
            "current",
        ] {
            assert!(
                ExactRoute::parse("anthropic", "claude-future", Some(method)).is_err(),
                "{method}"
            );
        }
        assert!(
            ExactRoute::parse(
                "anthropic",
                "claude-oauth@a:claude-future",
                Some("claude-oauth@b")
            )
            .is_err()
        );
    }
}
