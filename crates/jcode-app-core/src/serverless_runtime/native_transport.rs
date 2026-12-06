//! Cloud-native transports use the same wire builders and stream parsers as local.
use crate::message::{Message, StreamEvent, ToolDefinition};
use crate::provider::{
    Provider,
    external::{self, TenantNativeProviderSpec},
};
use futures::StreamExt;
use jcode_serverless::gateway::valid_served_model;
use std::sync::Arc;

/// Returned only once preflight has seen a substantive response. An initial
/// resolved model belongs to that accepted stream, never a rejected attempt.
pub(super) struct Accepted {
    pub(super) model: String,
    pub(super) stream: crate::provider::EventStream,
}

/// Retry only the current inference, never the gateway turn (which may already
/// have executed tools). Once preflight returns a stream, ownership irrevocably
/// passes to the agent. Auth, quota and context failures go to their own handlers.
pub(super) async fn complete(
    provider: Arc<dyn Provider>,
    retry_rate_limits: bool,
    messages: &[Message],
    tools: &[ToolDefinition],
    system: &str,
    token: &str,
    grant: &str,
) -> anyhow::Result<Accepted> {
    use jcode_provider_core::retry_after::{
        retry_after_from_error, retry_delay, should_retry_recoverable_rate_limit,
    };
    use jcode_provider_core::transport::{MAX_ATTEMPTS, RETRY_BASE_DELAY_MS};

    let mut attempt = 1;
    loop {
        let error = match preflight(provider.as_ref(), messages, tools, system, token, grant).await
        {
            Ok(stream) => return Ok(stream),
            Err(error) => error,
        };
        let hint = retry_after_from_error(&error);
        let transient = retryable_preflight(&error);
        if jcode_provider_core::retry_after::quota_reset_unix_ms_from_error(&error).is_some() {
            return Err(error);
        }
        if !transient
            && !should_retry_recoverable_rate_limit(&error.to_string(), hint, retry_rate_limits)
        {
            return Err(error);
        }
        if attempt == MAX_ATTEMPTS {
            // A persistent 429 goes back to the account router, not the
            // transport circuit breaker. Preserve its last reset deadline.
            return Err(if transient {
                error.context(crate::network_retry::HOSTED_RETRIES_EXHAUSTED)
            } else {
                error
            });
        }
        let delay = retry_delay(attempt, RETRY_BASE_DELAY_MS, hint);
        if let Some(report) = jcode_serverless::gateway::live_event_reporter() {
            report(jcode_serverless::gateway::LiveTurnEvent::Retrying {
                attempt: attempt + 1,
                max: MAX_ATTEMPTS,
                delay_ms: delay.as_millis() as u64,
            });
        }
        // Sleep in the turn future so cancellation also cancels retries.
        tokio::time::sleep(delay).await;
        attempt += 1;
    }
}

fn retryable_preflight(error: &anyhow::Error) -> bool {
    use crate::network_retry::{ProviderOverload, provider_overload};
    let message = error.to_string();
    (message == "native provider ended before response events"
        || jcode_provider_core::transport::is_transient_provider_error(&message))
        && (jcode_provider_core::transport::native_http_status(&message).is_some()
            || is_transport_error(error)
            // A typed overload is not a login failure, even if its prose
            // contains a status-like number (for example, "after 401ms").
            || matches!(provider_overload(&message), Some(ProviderOverload::Server))
            || !jcode_provider_core::classify_failover_error_message(&message).should_failover())
}

async fn preflight(
    provider: &dyn Provider,
    messages: &[Message],
    tools: &[ToolDefinition],
    system: &str,
    token: &str,
    grant: &str,
) -> anyhow::Result<Accepted> {
    let token = token.to_owned();
    let grant = grant.to_owned();
    let redact = move |text: &str| {
        text.replace(&token, "[REDACTED]")
            .replace(&grant, "[REDACTED]")
    };
    let outbound = crate::message::video::for_provider(messages, provider)?;
    let stream = provider
        .complete(&outbound, tools, system, None)
        .await
        .map_err(|error| sanitized_error(error, &redact))?;
    let mut stream = stream.map(move |event| match event {
        Err(error) => Err(sanitized_error(error, &redact)),
        Ok(StreamEvent::Error {
            message,
            retry_after_secs,
        }) => Ok(StreamEvent::Error {
            message: redact(&message),
            retry_after_secs,
        }),
        Ok(StreamEvent::ResolvedModel { model }) => Ok(StreamEvent::ResolvedModel {
            model: redact(&model),
        }),
        event => event,
    });
    let mut setup = Vec::new();
    let mut resolved = None;
    while let Some(event) = stream.next().await {
        let event = event?;
        if let StreamEvent::Error {
            message,
            retry_after_secs,
        } = event
        {
            return Err(jcode_provider_core::retry_after::error_with_retry_after(
                message,
                retry_after_secs
                    .map(std::time::Duration::from_secs)
                    .map(jcode_provider_core::retry_after::RetryAfter::from_duration),
            ));
        }
        if let StreamEvent::ResolvedModel { model } = &event
            && valid_served_model(model)
        {
            resolved = Some(model.clone());
        }
        let setup_only = is_setup(&event);
        setup.push(Ok(event));
        if !setup_only {
            return Ok(Accepted {
                model: resolved.unwrap_or_else(|| provider.model()),
                stream: Box::pin(futures::stream::iter(setup).chain(stream)),
            });
        }
        anyhow::ensure!(
            setup.len() < 1024,
            "native provider emitted too many setup events"
        );
    }
    anyhow::bail!("native provider ended before response events")
}

pub(super) fn is_setup(event: &StreamEvent) -> bool {
    match event {
        // Responses can open an empty reasoning item, then fail minutes later
        // with server_is_overloaded. These markers don't expose any content.
        // Buffer them only until the first real delta, never across a tool.
        StreamEvent::ThinkingStart | StreamEvent::ThinkingEnd => true,
        StreamEvent::ThinkingDelta(text) => text.is_empty(),
        // A reasoning item can also *finish* with only encrypted replay state.
        // Keep it for the accepted stream, never for a rejected attempt.
        StreamEvent::OpenAIReasoning { summary, .. } => summary.iter().all(String::is_empty),
        StreamEvent::ProviderNative { provider, item } => {
            provider == jcode_message_types::provider_native::PROVIDER_NATIVE_OPENAI
                && matches!(
                    item["type"].as_str(),
                    Some("reasoning_deadline" | "current_time_reminder")
                )
        }
        StreamEvent::ConnectionPhase { .. }
        | StreamEvent::CacheObservation(_)
        | StreamEvent::InputIncludesCache(_)
        | StreamEvent::CacheWriteTtls(_)
        | StreamEvent::MeteredCost(_)
        | StreamEvent::ServiceTier { .. }
        | StreamEvent::ServingRoute { .. }
        | StreamEvent::ConnectionType { .. }
        | StreamEvent::StatusDetail { .. }
        | StreamEvent::ResolvedModel { .. } => true,
        _ => false,
    }
}

#[derive(Debug)]
struct NativeTransportFailure(String);

impl std::fmt::Display for NativeTransportFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for NativeTransportFailure {}

pub(super) fn is_transport_error(error: &anyhow::Error) -> bool {
    error.is::<NativeTransportFailure>()
        || error
            .chain()
            .any(|source| source.is::<reqwest::Error>() || source.is::<NativeTransportFailure>())
}

pub(super) fn sanitized_error(
    error: anyhow::Error,
    redact: &impl Fn(&str) -> String,
) -> anyhow::Error {
    // Only bare, fixed unit errors contain no upstream detail or credentials.
    // Never infer model-switch or draft rollback permission from quoted text.
    if (error.is::<jcode_provider_core::models::ChatGptModelUnavailable>()
        || error.is::<jcode_provider_core::transport::TenantOpenAIHttpsEof>())
        && error.chain().len() == 1
    {
        return error;
    }
    let transport = is_transport_error(&error);
    let message = redact(&format!("{error:#}"));
    let retry = jcode_provider_core::retry_after::retry_after_from_error(&error)
        .map(jcode_provider_core::retry_after::RetryAfter::from_duration);
    let quota = jcode_provider_core::retry_after::quota_reset_unix_ms_from_error(&error);
    let error =
        jcode_provider_core::retry_after::error_with_provider_timing(message.clone(), retry, quota);
    if transport {
        error.context(NativeTransportFailure(message))
    } else {
        error
    }
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::*;

    fn reasoning(summary: Vec<String>) -> StreamEvent {
        StreamEvent::OpenAIReasoning {
            id: "rs_1".into(),
            summary,
            encrypted_content: Some("opaque".into()),
            status: Some("completed".into()),
        }
    }

    #[derive(Clone, Default)]
    struct Throttled(Arc<std::sync::atomic::AtomicUsize>);

    #[async_trait::async_trait]
    impl Provider for Throttled {
        async fn complete(
            &self,
            _: &[Message],
            _: &[ToolDefinition],
            _: &str,
            _: Option<&str>,
        ) -> anyhow::Result<crate::provider::EventStream> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(Box::pin(futures::stream::iter([
                Ok(StreamEvent::ThinkingStart),
                Ok(reasoning(vec![])),
                Ok(StreamEvent::Error {
                    message: "overloaded".into(),
                    retry_after_secs: Some(15),
                }),
            ])))
        }
        fn name(&self) -> &str {
            "throttled"
        }
        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(self.clone())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn retry_after_is_observed_and_cancelling_backoff_stops_requests() {
        use std::sync::atomic::Ordering;
        use std::time::Duration;
        let provider = Arc::new(Throttled::default());
        let request = complete(provider.clone(), true, &[], &[], "", "secret", "grant");
        assert!(
            tokio::time::timeout(Duration::from_secs(10), request)
                .await
                .is_err()
        );
        tokio::time::advance(Duration::from_secs(60)).await;
        assert_eq!(provider.0.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn empty_reasoning_does_not_bypass_the_inference_retry_budget() {
        let provider = Arc::new(Throttled::default());
        let error = complete(provider.clone(), false, &[], &[], "", "secret", "grant")
            .await
            .err()
            .expect("opening a reasoning item is not a successful response");
        assert_eq!(
            error.to_string(),
            crate::network_retry::HOSTED_RETRIES_EXHAUSTED
        );
        assert_eq!(
            provider.0.load(std::sync::atomic::Ordering::SeqCst),
            jcode_provider_core::transport::MAX_ATTEMPTS as usize
        );
    }

    #[test]
    fn overload_does_not_override_account_errors_or_terminal_receipts() {
        for message in [
            "Stream error: insufficient_quota (server_is_overloaded): quota exhausted",
            "Stream error: authentication_error (server_is_overloaded): 401 Unauthorized",
            "OpenAI API error 429 Too Many Requests: server_is_overloaded",
            "Stream error: server_is_overloaded: hosted turn explicitly cancelled",
            "Stream error: server_is_overloaded: tool outcome unknown: connection reset",
        ] {
            assert!(
                !retryable_preflight(&anyhow::Error::msg(message)),
                "{message}"
            );
        }
    }

    #[test]
    fn setup_stops_at_reasoning_content_or_a_native_action() {
        let native = |provider: &str, kind: &str| StreamEvent::ProviderNative {
            provider: provider.into(),
            item: serde_json::json!({"type":kind}),
        };
        assert!(is_setup(&StreamEvent::ThinkingStart));
        assert!(is_setup(&StreamEvent::ThinkingDelta(String::new())));
        assert!(is_setup(&reasoning(vec![String::new()])));
        assert!(!is_setup(&reasoning(vec![String::new(), "summary".into()])));
        assert!(is_setup(&native("openai", "current_time_reminder")));
        assert!(is_setup(&native("openai", "reasoning_deadline")));
        assert!(!is_setup(&StreamEvent::ThinkingDelta("summary".into())));
        assert!(!is_setup(&native("other", "reasoning_deadline")));
        for kind in ["web_search_call", "clock_call", "message_phase", "unknown"] {
            assert!(!is_setup(&native("openai", kind)), "{kind}");
        }
    }

    struct Fixture(bool);
    #[async_trait::async_trait]
    impl Provider for Fixture {
        async fn complete(
            &self,
            _: &[Message],
            _: &[ToolDefinition],
            _: &str,
            _: Option<&str>,
        ) -> anyhow::Result<crate::provider::EventStream> {
            let terminal = if self.0 {
                Ok(StreamEvent::TextDelta("response".into()))
            } else {
                Err(jcode_provider_core::retry_after::error_with_retry_after(
                    "429 tenant-token tenant-grant".into(),
                    Some(jcode_provider_core::retry_after::RetryAfter::from_duration(
                        std::time::Duration::from_secs(30),
                    )),
                ))
            };
            Ok(Box::pin(futures::stream::iter(vec![
                Ok(StreamEvent::StatusDetail {
                    detail: "connecting".into(),
                }),
                Ok(StreamEvent::ResolvedModel {
                    model: if self.0 { "gpt-actual" } else { "failed-model" }.into(),
                }),
                Ok(StreamEvent::ResolvedModel {
                    model: "tenant-token-tenant-grant".into(),
                }),
                Ok(StreamEvent::ThinkingStart),
                Ok(reasoning(vec![])),
                terminal,
            ])))
        }
        fn name(&self) -> &str {
            "fixture"
        }
        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(Self(self.0))
        }
    }

    #[tokio::test]
    async fn initial_error_after_status_remains_synchronous_and_redacted() {
        let error = match complete(
            Arc::new(Fixture(false)),
            true,
            &[],
            &[],
            "",
            "tenant-token",
            "tenant-grant",
        )
        .await
        {
            Err(error) => error,
            Ok(_) => {
                panic!("upstream error must reach account failover before exposing the stream")
            }
        };
        assert!(error.to_string().contains("429"));
        assert!(!error.to_string().contains("tenant-token"));
        assert!(!error.to_string().contains("tenant-grant"));
        assert!(!error.to_string().contains("failed-model"));
        assert!(jcode_provider_core::retry_after::retry_after_from_error(&error).is_some());
    }

    #[tokio::test]
    async fn successful_preflight_preserves_setup_and_payload_events() {
        let accepted = complete(
            Arc::new(Fixture(true)),
            true,
            &[],
            &[],
            "",
            "tenant-token",
            "tenant-grant",
        )
        .await
        .unwrap();
        assert_eq!(accepted.model, "gpt-actual");
        let mut stream = accepted.stream;
        assert!(matches!(
            stream.next().await.unwrap().unwrap(),
            StreamEvent::StatusDetail { .. }
        ));
        assert!(matches!(stream.next().await.unwrap().unwrap(),
            StreamEvent::ResolvedModel { model } if model == "gpt-actual"));
        assert!(matches!(stream.next().await.unwrap().unwrap(),
            StreamEvent::ResolvedModel { model } if model == "[REDACTED]-[REDACTED]"));
        assert!(matches!(
            stream.next().await.unwrap().unwrap(),
            StreamEvent::ThinkingStart
        ));
        assert!(matches!(stream.next().await.unwrap().unwrap(),
            StreamEvent::OpenAIReasoning { id, encrypted_content: Some(state), .. }
                if id == "rs_1" && state == "opaque"));
        assert!(
            matches!(stream.next().await.unwrap().unwrap(), StreamEvent::TextDelta(text) if text == "response")
        );
        assert!(stream.next().await.is_none());
    }

    #[test]
    fn tenant_https_eof_survives_redaction_only_when_bare() {
        use jcode_provider_core::transport::TenantOpenAIHttpsEof;
        let redact = |message: &str| message.replace("tenant-token", "[REDACTED]");
        let error = sanitized_error(TenantOpenAIHttpsEof.into(), &redact);
        let error = sanitized_error(error, &redact);
        assert!(error.is::<TenantOpenAIHttpsEof>());
        assert_eq!(error.chain().len(), 1);
        for error in [
            error.context("hosted turn not replayable: tenant-token"),
            anyhow::Error::msg(TenantOpenAIHttpsEof.to_string()),
        ] {
            let error = sanitized_error(error, &redact);
            assert!(!error.is::<TenantOpenAIHttpsEof>());
            assert!(!format!("{error:#?}").contains("tenant-token"));
        }
    }

    #[test]
    fn redacted_transport_errors_stay_nonrotating_even_with_429_in_context() {
        let transport = reqwest::Client::new().get("http://[").build().unwrap_err();
        let error = anyhow::Error::new(transport).context("429 tenant-token tenant-grant");
        let redact = |message: &str| {
            message
                .replace("tenant-token", "[REDACTED]")
                .replace("tenant-grant", "[REDACTED]")
        };
        let error = sanitized_error(error, &redact);
        let error = sanitized_error(error, &redact);
        assert!(is_transport_error(&error));
        assert!(!super::super::byok_error_should_rotate(&error));
        assert!(!format!("{error:#?}").contains("tenant-token"));
        assert!(!format!("{error:#?}").contains("tenant-grant"));
    }
}

type Fallbacks = Arc<std::sync::RwLock<external::TenantNativeFallbacks>>;

/// One entry per turn, including its worker forks (each starts empty). A new
/// route gets a fresh object, so late completions can only update the old one.
#[derive(Default)]
pub(super) struct TurnFallbacks(std::sync::Mutex<Option<([u8; 32], Fallbacks)>>);

impl TurnFallbacks {
    fn for_route(&self, key: [u8; 32]) -> Fallbacks {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((prior, state)) = &*slot
            && *prior == key
        {
            return state.clone();
        }
        let state = Fallbacks::default();
        *slot = Some((key, state.clone()));
        state
    }
}

pub(super) fn instantiate(
    provider: &super::ByokTenantProvider,
    credential: &super::TenantCredential,
    request: &super::byok_request::Completion<'_>,
    allow_model_fallback: bool,
    effort: Option<&str>,
) -> anyhow::Result<Arc<dyn Provider>> {
    let key = match provider.provider_name.as_str() {
        "openai" | "openai-api" | "openai-oauth" | "codex" => external::OPENAI_RUNTIME,
        "anthropic" | "claude" | "claude-api" | "claude-oauth" => external::ANTHROPIC_RUNTIME,
        name => anyhow::bail!("provider {name} has no tenant-native transport"),
    };
    let fallbacks = if key == external::OPENAI_RUNTIME
        && !request.messages.iter().any(|m| {
            m.content
                .iter()
                .any(|b| matches!(b, crate::message::ContentBlock::Video { .. }))
        }) {
        // Keep re-reading the vault for every inference. A slot may move, a
        // refresh may replace its token without a new routing revision, and a
        // previously automatic model can become a pin. Keep only a digest.
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        serde_json::to_writer(
            &mut hash,
            &(
                &provider.native_endpoint,
                &request.cache_key,
                request.model,
                effort,
                allow_model_fallback,
                &credential.slot,
                credential.routing_revision,
                credential.oauth,
                &credential.account_id,
                &credential.secret,
            ),
        )?;
        Some(provider.fallbacks.for_route(hash.finalize().into()))
    } else {
        None
    };
    external::instantiate_tenant_native_provider(
        key,
        TenantNativeProviderSpec {
            model: request.model.to_owned(),
            allow_model_fallback,
            fallbacks,
            access_token: credential.secret.clone(),
            oauth: credential.oauth,
            account_id: credential.account_id.clone(),
            endpoint: provider.native_endpoint.clone(),
        },
    )
}
