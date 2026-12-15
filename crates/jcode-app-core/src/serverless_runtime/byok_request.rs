//! Request-local authentication, renewal and account health at the native boundary.
use super::*;

/// The prompt and requested model stay fixed across account and credential retries.
pub(super) struct Completion<'a> {
    pub(super) model: &'a str,
    pub(super) messages: &'a [crate::message::Message],
    pub(super) tools: &'a [crate::message::ToolDefinition],
    pub(super) system: &'a str,
}

impl ByokTenantProvider {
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
        anyhow::ensure!(
            !route.known_exhausted,
            "selected serverless account has exhausted its usage quota"
        );
        anyhow::ensure!(
            self.routing_state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .healthy(route, request_started_at),
            "selected serverless account is cooling down"
        );
        let secret = self
            .fetch_secret_slot_with(
                &route.slot,
                revision,
                Some(account_oauth_mode(&self.provider_name, &route.account_key)?),
                None,
            )
            .await?;
        if let Some(oauth) = exact.as_ref().and_then(|pin| pin.oauth) {
            let actual_oauth = secret.oauth;
            anyhow::ensure!(
                oauth == actual_oauth,
                "exact route authentication type unavailable in selected account"
            );
        }
        let result = self
            .complete_with_secret(&secret, exact.is_none(), request)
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
        result
    }

    pub(super) async fn complete_with_secret(
        &self,
        credential: &TenantCredential,
        allow_model_fallback: bool,
        request: &Completion<'_>,
    ) -> Result<crate::provider::EventStream> {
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
            Err(error) if error.is::<RoutingRevisionChanged>() => return Err(error),
            Err(_) => return Err(error.context("auth proxy OAuth renewal unavailable")),
        };
        if renewed.secret == credential.secret {
            return Err(error.context("auth proxy did not replace rejected credential"));
        }
        let redact_error = |error: anyhow::Error| {
            native_transport::sanitized_error(error, &|message| {
                message.replace(&credential.secret, "[REDACTED]")
            })
        };
        let stream = self
            .complete_native(&renewed, allow_model_fallback, request)
            .await
            .map_err(redact_error)?;
        let rejected_secret = credential.secret.clone();
        use futures::StreamExt;
        Ok(Box::pin(stream.map(move |event| match event {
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
            event => event,
        })))
    }

    async fn complete_native(
        &self,
        credential: &TenantCredential,
        allow_model_fallback: bool,
        request: &Completion<'_>,
    ) -> Result<crate::provider::EventStream> {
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
        .map(|stream| turn_usage::observe(request.model, stream))
    }
}
