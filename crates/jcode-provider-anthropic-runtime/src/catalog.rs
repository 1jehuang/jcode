//! Live model discovery and persistent catalog lifecycle.

use super::*;

pub(super) fn local_scope_for_route(oauth: bool, account: Option<&str>) -> String {
    if oauth && let Some(label) = account {
        format!("oauth::{label}")
    } else {
        jcode_base::provider::anthropic_catalog_scope_for_route(oauth)
    }
}

/// Predict the local request route without refreshing a credential or fetching
/// a catalog. Auto tries OAuth first, even when an API key is also configured.
pub(super) fn cached_default_model(mode: AnthropicCredentialMode) -> Option<String> {
    let oauth = match mode {
        AnthropicCredentialMode::OAuth => true,
        AnthropicCredentialMode::ApiKey => false,
        AnthropicCredentialMode::Auto => auth::claude::load_credentials().is_ok_and(|creds| {
            let can_infer =
                creds.scopes.is_empty() || oauth::claude_scopes_have_inference(&creds.scopes);
            can_infer
                && (creds.expires_at > chrono::Utc::now().timestamp_millis()
                    || (!creds.refresh_token.is_empty()
                        && !auth::refresh_state::refresh_token_is_known_rejected(
                            "claude",
                            &creds.refresh_token,
                        )))
        }),
    };
    cached_default_for_scope(&local_scope_for_route(oauth, None))
}

fn cached_default_for_scope(scope: &str) -> Option<String> {
    let models = jcode_base::provider::cached_anthropic_model_ids_for_scope(scope)?;
    // The cache includes synthetic, opt-in [1m] aliases. Never opt in implicitly.
    let candidates: Vec<_> = models
        .iter()
        .map(String::as_str)
        .filter(|model| !is_1m_model(model) && !anthropic_model_is_retired(model))
        .collect();
    auth::lifecycle::ranked_flagship_for_provider("claude", &candidates)
}

impl AnthropicProvider {
    /// Construction can precede prefetch or credential resolution. Commit the
    /// actual login's selection once, before either Messages request is built.
    pub(super) fn model_for_submission(
        &self,
        oauth: bool,
        messages: &[Message],
        resume: Option<&str>,
    ) -> String {
        if !self.catalog_default.pending() {
            return self.model();
        }
        let scope = self.catalog_scope_for_route(oauth);
        let mut model = self.model.write().unwrap_or_else(|p| p.into_inner());
        if self.catalog_default.take_first_turn(messages, resume) {
            *model = cached_default_for_scope(&scope).unwrap_or_else(|| DEFAULT_MODEL.to_owned());
        }
        model.clone()
    }

    /// Fetch the live Anthropic model catalog using the resolved credential.
    ///
    /// Mirrors [`Provider::prefetch_models`] but returns the model ids to the
    /// caller (rather than only persisting them) so the doctor can assert the
    /// live `GET /v1/models` endpoint works and that the model under test is in
    /// the live catalog.
    pub async fn fetch_live_model_ids_for_doctor(&self) -> Result<Vec<String>> {
        anyhow::ensure!(
            self.tenant.is_none(),
            "tenant model discovery is owned by the vault"
        );
        let oauth_scope = self.catalog_scope_for_route(true);
        let api_scope = self.catalog_scope_for_route(false);
        let (token, is_oauth) = self.get_access_token().await?;
        let scope = if is_oauth { oauth_scope } else { api_scope };
        if token.trim().is_empty() {
            anyhow::bail!("resolved an empty Anthropic access token");
        }
        let catalog = if is_oauth {
            jcode_base::provider::fetch_anthropic_model_catalog_oauth(&token).await?
        } else {
            // Chat sends the transport snapshot captured at construction; a
            // named profile clears JCODE_ANTHROPIC_HEADERS right after this
            // provider is built, so re-reading env here would silently fall
            // back to global headers while chat keeps the profile overrides.
            let headers = self.direct_transport.effective_headers();
            jcode_base::provider::fetch_anthropic_model_catalog_with_headers(
                &token,
                headers.as_ref().ok(),
            )
            .await?
        };
        // Persist so the rest of the process benefits from the warm catalog,
        // exactly like the runtime's own prefetch.
        jcode_base::provider::persist_anthropic_model_catalog_for_scope(&scope, &catalog);
        if !catalog.context_limits.is_empty() {
            jcode_base::provider::populate_context_limits(catalog.context_limits.clone());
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
        if self.tenant.is_some() {
            return Ok(());
        }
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
        let catalog = if oauth {
            let (token, _) = self.get_oauth_access_token().await?;
            match jcode_base::provider::fetch_anthropic_model_catalog_oauth(&token).await {
                Ok(catalog) => catalog,
                Err(err) if is_oauth_catalog_auth_error(&err.to_string()) => {
                    let token = force_refresh_oauth_token(
                        Arc::clone(&self.credentials),
                        &self.oauth_refresh_label(),
                    )
                    .await?;
                    jcode_base::provider::fetch_anthropic_model_catalog_oauth(&token).await?
                }
                Err(err) => return Err(err),
            }
        } else {
            // Same header parity as the doctor path: use the transport
            // snapshot captured at construction (profile overrides intact
            // even after the named-profile env is cleared), not a fresh env
            // read that would fall back to global headers.
            let headers = self.direct_transport.effective_headers();
            jcode_base::provider::fetch_anthropic_model_catalog_with_headers(
                &self.direct_api_key()?,
                headers.as_ref().ok(),
            )
            .await?
        };
        jcode_base::provider::persist_anthropic_model_catalog_for_scope(scope, &catalog);
        if !catalog.context_limits.is_empty() {
            jcode_base::provider::populate_context_limits(catalog.context_limits);
        }
        jcode_base::provider::populate_anthropic_models_for_scope(scope, catalog.available_models);
        Ok(())
    }
}
