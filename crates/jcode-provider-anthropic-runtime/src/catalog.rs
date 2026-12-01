//! Purpose: discover native Anthropic models and preserve scoped last-good catalogs.
//! Inbound: runtime prefetch, explicit refresh, and doctor discovery.
//! Outbound: official Anthropic catalog HTTP only for official credentials/routes.

use super::*;

impl AnthropicProvider {
    /// Fetch the live Anthropic model catalog using the resolved credential.
    ///
    /// Mirrors [`Provider::prefetch_models`] but returns the model ids to the
    /// caller (rather than only persisting them) so the doctor can assert the
    /// live `GET /v1/models` endpoint works and that the model under test is in
    /// the live catalog.
    pub async fn fetch_live_model_ids_for_doctor(&self) -> Result<Vec<String>> {
        let oauth_scope = self.catalog_scope_for_route(true);
        let api_scope = self.catalog_scope_for_route(false);
        let (token, is_oauth) = self.get_access_token().await?;
        if !is_oauth && self.direct_transport.api_url != API_URL {
            anyhow::bail!(
                "Live model discovery is unavailable for this Anthropic-compatible endpoint; configure its models explicitly"
            );
        }
        let scope = if is_oauth { oauth_scope } else { api_scope };
        if token.trim().is_empty() {
            anyhow::bail!("resolved an empty Anthropic access token");
        }
        let catalog = if is_oauth {
            jcode_base::provider::fetch_anthropic_model_catalog_oauth(&token).await?
        } else {
            jcode_base::provider::fetch_anthropic_model_catalog(&token).await?
        };
        // Persist so the rest of the process benefits from the warm catalog,
        // exactly like the runtime's own prefetch.
        jcode_base::provider::persist_anthropic_model_catalog_for_scope(&scope, &catalog);
        if !catalog.context_limits.is_empty() {
            jcode_base::provider::populate_context_limits_for_scope(
                "claude",
                &scope,
                catalog.context_limits.clone(),
            );
        }
        if !catalog.available_models.is_empty() {
            jcode_base::provider::populate_anthropic_models_for_scope(
                &scope,
                catalog.available_models.clone(),
            );
        }
        Ok(catalog.available_models)
    }

    pub(super) async fn refresh_catalogs(&self, force: bool) -> Result<()> {
        // Custom messages gateways must never leak their API keys to the
        // official catalog. Genuine subscription OAuth may still discover
        // directly even when messages are routed through a local proxy.
        let custom_gateway = self.direct_transport.api_url != API_URL;
        let mut errors = Vec::new();
        // Catalog discovery must not mutate the selected chat credential mode.
        // A failed API route must not suppress discovery via OAuth.
        for oauth in [false, true] {
            if custom_gateway && !oauth {
                continue;
            }
            let configured = if oauth {
                auth::claude::load_credentials().is_ok()
            } else {
                self.direct_api_key().is_ok()
            };
            if !configured {
                continue;
            }
            let scope = self.catalog_scope_for_route(oauth);
            let started = if force {
                jcode_base::provider::begin_forced_anthropic_model_catalog_refresh_for_scope(&scope)
            } else {
                jcode_base::provider::begin_anthropic_model_catalog_refresh_for_scope(&scope)
            };
            if !started {
                continue;
            }
            let result = self.refresh_model_catalog_for_route(oauth, &scope).await;
            jcode_base::provider::finish_anthropic_model_catalog_refresh_for_scope(&scope);
            if let Err(err) = result {
                let message = format!(
                    "Anthropic {} model catalog refresh failed; keeping cached list: {err}",
                    if oauth { "OAuth" } else { "API key" }
                );
                jcode_base::logging::warn(&message);
                errors.push(message);
            }
        }
        if force && !errors.is_empty() {
            anyhow::bail!("{}", errors.join("; "));
        }
        Ok(())
    }

    pub(super) async fn refresh_model_catalog_for_route(
        &self,
        oauth: bool,
        scope: &str,
    ) -> Result<()> {
        if !oauth && self.direct_transport.api_url != API_URL {
            anyhow::bail!(
                "Live model discovery is unavailable for this Anthropic-compatible endpoint; configure its models explicitly"
            );
        }
        let catalog = if oauth {
            let (token, _) = self.get_oauth_access_token().await?;
            match jcode_base::provider::fetch_anthropic_model_catalog_oauth(&token).await {
                Ok(catalog) => catalog,
                Err(err) if is_oauth_catalog_auth_error(&err.to_string()) => {
                    let token = force_refresh_oauth_token(
                        Arc::clone(&self.credentials),
                        self.account_pin.clone(),
                    )
                    .await?;
                    jcode_base::provider::fetch_anthropic_model_catalog_oauth(&token).await?
                }
                Err(err) => return Err(err),
            }
        } else {
            jcode_base::provider::fetch_anthropic_model_catalog(&self.direct_api_key()?).await?
        };
        jcode_base::provider::persist_anthropic_model_catalog_for_scope(scope, &catalog);
        if !catalog.context_limits.is_empty() {
            jcode_base::provider::populate_context_limits_for_scope(
                "claude",
                scope,
                catalog.context_limits,
            );
        }
        jcode_base::provider::populate_anthropic_models_for_scope(scope, catalog.available_models);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn gateway_catalog_discovery_stops_before_http() {
        let _lock = jcode_base::storage::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let previous = std::env::var_os("JCODE_HOME");
        jcode_base::env::set_var("JCODE_HOME", home.path());
        struct RestoreHome(Option<std::ffi::OsString>);
        impl Drop for RestoreHome {
            fn drop(&mut self) {
                match &self.0 {
                    Some(value) => jcode_base::env::set_var("JCODE_HOME", value),
                    None => jcode_base::env::remove_var("JCODE_HOME"),
                }
            }
        }
        let _restore = RestoreHome(previous);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut provider = AnthropicProvider::new();
        provider.direct_transport.api_url =
            format!("http://{}/v1/messages", listener.local_addr().unwrap());
        provider.profile_api_key = Some(Ok("fixture-gateway-key".to_string()));
        *provider.credential_mode.write().await = AnthropicCredentialMode::ApiKey;
        let scope = provider.catalog_scope_for_route(false);
        let err = provider
            .fetch_live_model_ids_for_doctor()
            .await
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("Live model discovery is unavailable")
        );
        let err = provider
            .refresh_model_catalog_for_route(false, &scope)
            .await
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("Live model discovery is unavailable")
        );
        // Both return our local error before the fixed official HTTP fetch is
        // called. They also issue no request to the gateway.
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert!(jcode_base::provider::cached_anthropic_model_ids_for_scope(&scope).is_none());
    }
}
