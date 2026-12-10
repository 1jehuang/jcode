//! Cloud-native transports use the same wire builders and stream parsers as local.
use crate::message::{Message, StreamEvent, ToolDefinition};
use crate::provider::{
    Provider,
    external::{self, TenantNativeProviderSpec},
};
use futures::StreamExt;
use std::sync::Arc;

/// Consume only setup events before exposing the stream. Initial HTTP/auth/quota
/// errors must remain synchronous so the tenant account router can fail over.
pub(super) async fn complete(
    provider: Arc<dyn Provider>,
    messages: &[Message],
    tools: &[ToolDefinition],
    system: &str,
    token: &str,
    grant: &str,
) -> anyhow::Result<crate::provider::EventStream> {
    let token = token.to_owned();
    let grant = grant.to_owned();
    let redact = move |text: &str| {
        text.replace(&token, "[REDACTED]")
            .replace(&grant, "[REDACTED]")
    };
    let stream = provider
        .complete(messages, tools, system, None)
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
        event => event,
    });
    let mut setup = Vec::new();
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
        let setup_only = matches!(
            &event,
            StreamEvent::ConnectionPhase { .. }
                | StreamEvent::ConnectionType { .. }
                | StreamEvent::StatusDetail { .. }
                | StreamEvent::ResolvedModel { .. }
        );
        setup.push(Ok(event));
        if !setup_only {
            return Ok(Box::pin(futures::stream::iter(setup).chain(stream)));
        }
        anyhow::ensure!(
            setup.len() < 1024,
            "native provider emitted too many setup events"
        );
    }
    anyhow::bail!("native provider ended before response events")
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
    let transport = is_transport_error(&error);
    let message = redact(&format!("{error:#}"));
    let retry = jcode_provider_core::retry_after::retry_after_from_error(&error)
        .map(jcode_provider_core::retry_after::RetryAfter::from_duration);
    let error = jcode_provider_core::retry_after::error_with_retry_after(message.clone(), retry);
    if transport {
        error.context(NativeTransportFailure(message))
    } else {
        error
    }
}

pub(super) fn instantiate(
    provider: &str,
    model: &str,
    token: &str,
    oauth: bool,
    account_id: Option<String>,
    endpoint: Option<String>,
) -> anyhow::Result<Arc<dyn Provider>> {
    let key = match provider {
        "openai" | "openai-api" | "openai-oauth" | "codex" => external::OPENAI_RUNTIME,
        "anthropic" | "claude" | "claude-api" | "claude-oauth" => external::ANTHROPIC_RUNTIME,
        _ => anyhow::bail!("provider {provider} has no tenant-native transport"),
    };
    external::instantiate_tenant_native_provider(
        key,
        TenantNativeProviderSpec {
            model: model.to_owned(),
            access_token: token.to_owned(),
            oauth,
            account_id,
            endpoint,
        },
    )
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::*;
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
        assert!(jcode_provider_core::retry_after::retry_after_from_error(&error).is_some());
    }

    #[tokio::test]
    async fn successful_preflight_preserves_setup_and_payload_events() {
        let mut stream = complete(
            Arc::new(Fixture(true)),
            &[],
            &[],
            "",
            "tenant-token",
            "tenant-grant",
        )
        .await
        .unwrap();
        assert!(matches!(
            stream.next().await.unwrap().unwrap(),
            StreamEvent::StatusDetail { .. }
        ));
        assert!(
            matches!(stream.next().await.unwrap().unwrap(), StreamEvent::TextDelta(text) if text == "response")
        );
        assert!(stream.next().await.is_none());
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
