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
                retry_after_secs.map(std::time::Duration::from_secs),
            ));
        }
        let setup_only = matches!(
            &event,
            StreamEvent::ConnectionPhase { .. }
                | StreamEvent::ConnectionType { .. }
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

fn sanitized_error(error: anyhow::Error, redact: &impl Fn(&str) -> String) -> anyhow::Error {
    let retry = jcode_provider_core::retry_after::retry_after_from_error(&error);
    jcode_provider_core::retry_after::error_with_retry_after(redact(&format!("{error:#}")), retry)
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
