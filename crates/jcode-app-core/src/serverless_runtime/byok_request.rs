//! Request-local authentication, renewal and account health at the native boundary.
use super::*;

/// Pre-policy clients sent an exact model even for a cold start. A named,
/// pool-approved source can offer the same login via the existing client
/// consent protocol. Never change credentials or replay the turn here.
pub(super) fn legacy_plan_offer(
    route: &jcode_provider_core::VaultAccountRoute,
    messages: &[crate::message::Message],
) -> anyhow::Error {
    use jcode_provider_core::models::{CHATGPT_PLAN_ALTERNATIVE, DEFAULT_OPENAI_MODEL};
    let Some(label) = route.account_key.strip_prefix("openai:") else {
        return jcode_provider_core::models::ChatGptModelUnavailable.into();
    };
    let estimated_input_chars = messages
        .iter()
        .flat_map(|m| &m.content)
        .filter_map(|part| match part {
            crate::message::ContentBlock::Text { text, .. } => Some(text.chars().count()),
            _ => None,
        })
        .sum::<usize>();
    let prompt = jcode_provider_core::ProviderFailoverPrompt {
        from_provider: "openai".into(),
        from_label: DEFAULT_OPENAI_MODEL.into(),
        to_provider: "openai".into(),
        to_label: format!("{CHATGPT_PLAN_ALTERNATIVE} on this ChatGPT account"),
        target_route: Some(format!("openai-oauth@{label}:{CHATGPT_PLAN_ALTERNATIVE}")),
        reason: "This ChatGPT account doesn't include the default model.".into(),
        estimated_input_chars,
        estimated_input_tokens: estimated_input_chars.div_ceil(4),
    };
    anyhow::Error::msg(prompt.to_error_message())
}

/// The prompt and requested model stay fixed across account and credential retries.
pub(super) struct Completion<'a> {
    pub(super) model: &'a str,
    pub(super) messages: &'a [crate::message::Message],
    pub(super) tools: &'a [crate::message::ToolDefinition],
    pub(super) system: &'a str,
}

impl ByokTenantProvider {
    pub(super) async fn fetch_secret_slot_with(
        &self,
        slot: &str,
        revision: Option<u64>,
        oauth_hint: Option<bool>,
        rejected_secret: Option<&str>,
    ) -> Result<TenantCredential> {
        let url = format!(
            "{}/v1/vault/credential{}",
            self.proxy_endpoint.trim_end_matches('/'),
            if rejected_secret.is_some() {
                "/refresh"
            } else {
                ""
            },
        );
        let request = if let Some(rejected_secret) = rejected_secret {
            self.client
                .post(&url)
                .json(&serde_json::json!({"rejected_secret": rejected_secret}))
        } else {
            self.client.get(&url)
        };
        let resp = request
            .header(jcode_serverless::auth_proxy::GRANT_HEADER, &self.grant)
            .header(jcode_serverless::auth_proxy::PROVIDER_HEADER, slot)
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("auth proxy credential unavailable"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            // This is the proxy's fixed credential GET response, not an
            // upstream error. Never infer a login failure from a generic 503.
            const RENEWAL_FAILED: &str = "credential refresh unavailable";
            let renewal_failed = status == reqwest::StatusCode::SERVICE_UNAVAILABLE
                && rejected_secret.is_none()
                && oauth_hint == Some(true)
                && resp.content_length() == Some(RENEWAL_FAILED.len() as u64)
                && resp.bytes().await.is_ok_and(|body| body == RENEWAL_FAILED);
            // Neither error carries a revision. A concurrent upload can move
            // a different login into this slot. Re-resolve before requesting
            // any write, and only repair a confirmed, unchanged snapshot.
            if (status == reqwest::StatusCode::NOT_FOUND || renewal_failed)
                && let Some(old) = revision
                && let Ok(Some(fresh)) = self.fetch_routing().await
                && fresh.routing.is_some_and(|m| {
                    m.version == jcode_provider_core::VAULT_ROUTING_MANIFEST_VERSION
                })
            {
                if fresh.routing_revision > old {
                    return Err(VaultRouteError::RevisionChanged.into());
                }
                if renewal_failed && fresh.routing_revision == old {
                    return Err(VaultRouteError::RenewalUnavailable.into());
                }
            }
            if status == reqwest::StatusCode::NOT_FOUND {
                anyhow::bail!("no BYOK credential in AuthProxy for provider `{slot}` ({status})");
            }
            anyhow::bail!("auth proxy credential unavailable ({status})");
        }
        let val: serde_json::Value = resp
            .json()
            .await
            .map_err(|_| anyhow::anyhow!("malformed AuthProxy credential response"))?;
        if revision.is_some_and(|revision| val["routing_revision"].as_u64() != Some(revision)) {
            return Err(VaultRouteError::RevisionChanged.into());
        }
        let secret = val["secret"]
            .as_str()
            .filter(|secret| !secret.trim().is_empty())
            .ok_or_else(|| anyhow::anyhow!("malformed AuthProxy credential response"))?
            .to_owned();
        let jwt_account = (self.provider_name == "openai")
            .then(|| crate::auth::codex::extract_account_id(&secret))
            .flatten();
        let oauth = oauth_hint.unwrap_or_else(|| {
            secret.starts_with("sk-ant-oat")
                || val["expires_at_unix_ms"].as_i64().is_some()
                || val["id_token"].as_str().is_some()
                || jwt_account.is_some()
        });
        anyhow::ensure!(
            self.provider_name != "openai"
                || oauth_hint.is_some()
                || oauth
                || secret.starts_with("sk-"),
            "OpenAI credential authentication type requires vault routing metadata"
        );
        Ok(TenantCredential {
            secret,
            oauth,
            account_id: val["account_id"]
                .as_str()
                .map(str::to_owned)
                .or(jwt_account),
            slot: slot.to_owned(),
            routing_revision: revision,
        })
    }

    /// Reserve only after verifying the proxy revision, before allowing the
    /// next upload, and never hold the short read gate during model I/O.
    pub(super) async fn fetch_route(
        &self,
        route: &jcode_provider_core::VaultAccountRoute,
        source: Option<&jcode_provider_core::VaultAccountRoute>,
        revision: Option<u64>,
    ) -> Result<TenantCredential> {
        let read = self.vault_routes.read().await?;
        let credential = self
            .fetch_secret_slot_with(
                &route.slot,
                revision,
                Some(account_oauth_mode(&self.provider_name, &route.account_key)?),
                None,
            )
            .await?;
        read.reserve(Some(route))?;
        if let Some(source) = source {
            read.reserve(Some(source))?;
        }
        Ok(credential)
    }

    /// Manual pins and a primary outside a pool share health policy. Neither
    /// may bypass a known cooldown or infer permission to switch accounts.
    pub(super) async fn complete_single_route(
        &self,
        route: &jcode_provider_core::VaultAccountRoute,
        revision: Option<u64>,
        exact: Option<exact_route::ExactRoute>,
        request: &Completion<'_>,
    ) -> Result<crate::provider::EventStream> {
        let request_started_at = routing::now_unix_ms();
        anyhow::ensure!(!route.known_exhausted, VaultRouteError::Exhausted);
        anyhow::ensure!(
            self.routing_state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .healthy(route, request_started_at),
            VaultRouteError::CoolingDown
        );
        let secret = self.fetch_route(route, None, revision).await?;
        if let Some(oauth) = exact.as_ref().and_then(|pin| pin.oauth) {
            let actual_oauth = secret.oauth;
            anyhow::ensure!(
                oauth == actual_oauth,
                "exact route authentication type unavailable in selected account"
            );
        }
        let result = self
            .complete_with_secret(
                &secret,
                exact
                    .as_ref()
                    .is_none_or(|r| r.allow_model_fallback == Some(true)),
                request,
            )
            .await;
        match &result {
            Ok(_) => self.record_success(route, request_started_at)?,
            Err(error) if byok_error_should_rotate(error) => {
                let observed_at = routing::now_unix_ms();
                let until = observed_at.saturating_add(
                    byok_failure_cooldown(error)
                        .as_millis()
                        .min(u128::from(u64::MAX)) as u64,
                );
                self.record_failure(route, until, observed_at)?;
            }
            Err(_) => {}
        }
        result.map(|accepted| turn_usage::observe(request.model, Some(route), accepted))
    }

    pub(super) async fn complete_with_secret(
        &self,
        credential: &TenantCredential,
        allow_model_fallback: bool,
        request: &Completion<'_>,
    ) -> Result<native_transport::Accepted> {
        let initial = self
            .complete_native(credential, allow_model_fallback, request)
            .await;
        let error = match initial {
            Err(error) if credential.oauth && initial_auth_rejection(&error) => error,
            result => return result,
        };
        // Native preflight returns errors only before substantive output. Once
        // a stream is returned, neither refresh nor account failover may replay
        // its messages/tools. Refresh tokens remain exclusively in AuthProxy.
        let read = self.vault_routes.read().await?;
        let renewed = match self
            .fetch_secret_slot_with(
                &credential.slot,
                credential.routing_revision,
                Some(true),
                Some(&credential.secret),
            )
            .await
        {
            Ok(renewed) => renewed,
            Err(error) if error.is::<VaultRouteError>() => return Err(error),
            Err(_) => return Err(error.context("auth proxy OAuth renewal unavailable")),
        };
        drop(read);
        if renewed.secret == credential.secret {
            return Err(error.context("auth proxy did not replace rejected credential"));
        }
        let redact_error = |error: anyhow::Error| {
            native_transport::sanitized_error(error, &|message| {
                message.replace(&credential.secret, "[REDACTED]")
            })
        };
        let mut accepted = self
            .complete_native(&renewed, allow_model_fallback, request)
            .await
            .map_err(redact_error)?;
        let rejected_secret = credential.secret.clone();
        use futures::StreamExt;
        if accepted.model.contains(&rejected_secret) {
            accepted.model = request.model.to_owned();
        }
        accepted.stream = Box::pin(accepted.stream.map(move |event| match event {
            Err(error) => Err(native_transport::sanitized_error(error, &|message| {
                message.replace(&rejected_secret, "[REDACTED]")
            })),
            Ok(crate::message::StreamEvent::Error {
                message,
                retry_after_secs,
            }) => Ok(crate::message::StreamEvent::Error {
                message: message.replace(&rejected_secret, "[REDACTED]"),
                retry_after_secs,
            }),
            Ok(crate::message::StreamEvent::ResolvedModel { model }) => {
                Ok(crate::message::StreamEvent::ResolvedModel {
                    model: model.replace(&rejected_secret, "[REDACTED]"),
                })
            }
            event => event,
        }));
        Ok(accepted)
    }

    async fn complete_native(
        &self,
        credential: &TenantCredential,
        allow_model_fallback: bool,
        request: &Completion<'_>,
    ) -> Result<native_transport::Accepted> {
        let provider = native_transport::instantiate(
            &self.provider_name,
            request.model,
            allow_model_fallback,
            &credential.secret,
            credential.oauth,
            credential.account_id.clone(),
            self.native_endpoint.clone(),
        )?;
        if let Some(effort) = self.reasoning_effort() {
            provider.set_reasoning_effort(&effort)?;
        }
        native_transport::complete(
            provider,
            self.retry_recoverable_rate_limits
                .load(std::sync::atomic::Ordering::Acquire),
            request.messages,
            request.tools,
            request.system,
            &credential.secret,
            &self.grant,
        )
        .await
    }
}
