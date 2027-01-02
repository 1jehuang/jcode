//! Request-local authentication, renewal and account health at the native boundary.
use super::*;

/// The exact default sent before clients distinguished pins from automatic
/// models. A newer default must not extend this exception to additional pins.
pub(super) const PRE_POLICY_OPENAI_DEFAULT: &str = "gpt-6.1-sol";

/// Pre-policy clients sent an exact model even for a cold start. A named,
/// pool-approved source can offer the same login via the existing client
/// consent protocol. Never change credentials or replay the turn here.
pub(super) fn legacy_plan_offer(
    route: &jcode_provider_core::VaultAccountRoute,
    messages: &[crate::message::Message],
) -> anyhow::Error {
    use jcode_provider_core::models::CHATGPT_PLAN_ALTERNATIVE;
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
        from_label: PRE_POLICY_OPENAI_DEFAULT.into(),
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
    pub(super) cache_key: Option<String>,
    pub(super) messages: &'a [crate::message::Message],
    pub(super) tools: &'a [crate::message::ToolDefinition],
    pub(super) system: &'a str,
    pub(super) rejected: Option<RejectedCredential>,
}

/// Only retained when a concurrent upload interrupts forced renewal. Never
/// cache this in a provider, a fork or persistent account health.
pub(super) struct RejectedCredential {
    secret: String,
    grant: jcode_serverless::SecretString,
    account_id: Option<String>,
    error: anyhow::Error,
}

impl ByokTenantProvider {
    pub(super) fn cache_key(&self) -> Option<String> {
        self.cache_key
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn note_served(&self, account_key: &str) {
        *self
            .served_account
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(account_key.to_string());
    }

    pub(super) async fn record_success(
        &self,
        route: &jcode_provider_core::VaultAccountRoute,
        started: u64,
    ) {
        self.note_served(&route.account_key);
        // A stream already exists. Failed affinity bookkeeping must not
        // discard it or turn it into a retryable inference error.
        if self
            .routing_state
            .update(|state| state.mark_success(route, started))
            .await
            .is_err()
        {
            crate::logging::warn("Could not save tenant account health after accepted inference");
        }
    }

    pub(super) async fn record_failure(
        &self,
        route: &jcode_provider_core::VaultAccountRoute,
        error: &anyhow::Error,
    ) -> Result<routing::RoutingState> {
        let observed = routing::now_unix_ms();
        // Transport retry hints and account-wide plan resets are not
        // interchangeable. Only the provider's structured denial establishes
        // a quota reset, which can be hours or days away.
        let reset = jcode_provider_core::retry_after::quota_reset_unix_ms_from_error(error);
        let until = reset.unwrap_or_else(|| {
            observed.saturating_add(byok_failure_cooldown(error).as_millis() as u64)
        });
        self.routing_state
            .update(|state| {
                if let Some(reset) = reset {
                    state.mark_exhausted(route, reset, observed);
                } else {
                    state.mark_unavailable(route, until, observed);
                }
            })
            .await
    }

    pub(super) async fn fetch_routing(&self) -> Result<Option<RoutingSnapshot>> {
        let response = self
            .client
            .get(format!(
                "{}/v1/vault/routing",
                self.proxy_endpoint.trim_end_matches('/')
            ))
            .header(
                jcode_serverless::auth_proxy::GRANT_HEADER,
                self.grant.current()?.expose(),
            )
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("auth proxy routing unavailable"))?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None); // Legacy proxy: primary only, never guess slots.
        }
        if !response.status().is_success() {
            anyhow::bail!("auth proxy routing unavailable ({})", response.status());
        }
        let mut snapshot: RoutingSnapshot = response
            .json()
            .await
            .map_err(|_| anyhow::anyhow!("malformed AuthProxy routing response"))?;
        // Rebind the same dated evidence to stable identities on *every*
        // revision. No client hint can add a slot or change pool membership.
        if let Some(manifest) = &mut snapshot.routing
            && manifest.version == jcode_provider_core::VAULT_ROUTING_MANIFEST_VERSION
            && let Some(quota) = self.turn_quota.get()
        {
            let now = routing::now_unix_ms();
            for route in &mut manifest.routes {
                if let Some(&sample) = quota.get(&route.account_key) {
                    route.apply_turn_quota(sample, now);
                }
            }
        }
        Ok(Some(snapshot))
    }

    #[cfg(test)]
    pub(super) async fn fetch_secret_slot(
        &self,
        slot: &str,
        revision: Option<u64>,
    ) -> Result<TenantCredential> {
        self.fetch_secret_slot_with(slot, revision, None, None)
            .await
    }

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
        let grant = self.grant.current()?;
        let resp = request
            .header(jcode_serverless::auth_proxy::GRANT_HEADER, grant.expose())
            .header(jcode_serverless::auth_proxy::PROVIDER_HEADER, slot)
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("auth proxy credential unavailable"))?;
        if !resp.status().is_success() {
            let status = resp.status();
            // This is the proxy's fixed credential response, not an
            // upstream error. Never infer a login failure from a generic 503.
            const RENEWAL_FAILED: &str = "credential refresh unavailable";
            let renewal_failed = status == reqwest::StatusCode::SERVICE_UNAVAILABLE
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
                // Only an initial GET can ask the relay to sync. A rejected
                // token's POST can only discover that the slot has moved.
                if renewal_failed && rejected_secret.is_none() && fresh.routing_revision == old {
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
            grant,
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
        request: &mut Completion<'_>,
    ) -> Result<crate::provider::EventStream> {
        let request_started_at = routing::now_unix_ms();
        let health = self.routing_state.read().await?;
        health.require_healthy(route, request_started_at)?;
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
                secret,
                exact
                    .as_ref()
                    .is_none_or(|r| r.allow_model_fallback == Some(true)),
                request,
            )
            .await;
        match &result {
            Ok(_) => self.record_success(route, request_started_at).await,
            Err(error) if byok_failover(error).should_mark_provider_unavailable() => {
                self.record_failure(route, error).await?;
            }
            Err(_) => {}
        }
        result.map(|accepted| turn_usage::observe(request.model, Some(route), accepted))
    }

    pub(super) async fn complete_with_secret(
        &self,
        credential: TenantCredential,
        allow_model_fallback: bool,
        request: &mut Completion<'_>,
    ) -> Result<native_transport::Accepted> {
        let (renewed, rejected) = if let Some(rejected) = request.rejected.take() {
            // The same account was resolved again on a newer revision. This
            // is the replacement, not a new attempt with a fresh retry budget.
            (credential, rejected)
        } else {
            // Auth rejection is retryable only before substantive output.
            let error = match self
                .complete_native(&credential, allow_model_fallback, request)
                .await
            {
                Err(error) if credential.oauth && initial_auth_rejection(&error) => error,
                result => return result,
            };
            let rejected = RejectedCredential {
                secret: credential.secret,
                grant: credential.grant,
                account_id: credential.account_id,
                error,
            };
            let _read = self.vault_routes.read().await?;
            match self
                .fetch_secret_slot_with(
                    &credential.slot,
                    credential.routing_revision,
                    Some(true),
                    Some(&rejected.secret),
                )
                .await
            {
                Ok(renewed) => (renewed, rejected),
                Err(error) if error.is::<VaultRouteError>() => {
                    request.rejected = Some(rejected);
                    return Err(error);
                }
                Err(_) => {
                    return Err(rejected
                        .error
                        .context("auth proxy OAuth renewal unavailable"));
                }
            }
        };
        // The label can survive a sign-in to another ChatGPT account. If the
        // original request had an upstream id, require it on the replacement.
        if !renewed.oauth
            || (rejected.account_id.is_some() && renewed.account_id != rejected.account_id)
        {
            request.rejected = Some(rejected);
            return Err(VaultRouteError::RenewalUnavailable.into());
        }
        if renewed.secret == rejected.secret {
            return Err(rejected
                .error
                .context("auth proxy did not replace rejected credential"));
        }
        let redact = move |message: &str| {
            message
                .replace(&rejected.secret, "[REDACTED]")
                .replace(rejected.grant.expose(), "[REDACTED]")
        };
        let mut accepted = self
            .complete_native(&renewed, allow_model_fallback, request)
            .await
            .map_err(|error| native_transport::sanitized_error(error, &redact))?;
        use futures::StreamExt;
        if redact(&accepted.model) != accepted.model {
            accepted.model = request.model.to_owned();
        }
        accepted.stream = Box::pin(accepted.stream.map(move |event| match event {
            Err(error) => Err(native_transport::sanitized_error(error, &redact)),
            Ok(crate::message::StreamEvent::Error {
                message,
                retry_after_secs,
            }) => Ok(crate::message::StreamEvent::Error {
                message: redact(&message),
                retry_after_secs,
            }),
            Ok(crate::message::StreamEvent::ResolvedModel { model }) => {
                Ok(crate::message::StreamEvent::ResolvedModel {
                    model: redact(&model),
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
        let effort = self.reasoning_effort();
        let provider = native_transport::instantiate(
            self,
            credential,
            request,
            allow_model_fallback,
            effort.as_deref(),
        )?;
        if let Some(key) = &request.cache_key {
            provider.set_session_id(key);
        }
        if let Some(effort) = effort {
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
            credential.grant.expose(),
        )
        .await
    }
}
