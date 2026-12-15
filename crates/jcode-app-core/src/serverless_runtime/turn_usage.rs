//! Capture cumulative frames once per native provider request. Never infer usage
//! from relay-supplied messages, transcript size, or the last context window.
use crate::{message::StreamEvent, provider::EventStream};
use futures::StreamExt;
use jcode_serverless::gateway::TurnUsage;
use std::{
    future::Future,
    sync::{Arc, Mutex},
};

tokio::task_local! {
    static ATTEMPTS: Arc<Mutex<Vec<Attempt>>>;
    static LIVE_PROVIDER: String;
}

#[derive(Default)]
struct Attempt {
    model: String,
    input: Option<u64>,
    output: Option<u64>,
    read: Option<u64>,
    write: Option<u64>,
    /// Streamed text/reasoning bytes, for a live output estimate before the
    /// provider reports its final output count. Never used for billing.
    streamed_bytes: u64,
}

pub(super) async fn capture<T>(
    provider: &str,
    model: &str,
    f: impl Future<Output = T>,
) -> (T, TurnUsage) {
    let attempts = Arc::default();
    let result = ATTEMPTS
        .scope(
            Arc::clone(&attempts),
            LIVE_PROVIDER.scope(provider.to_owned(), f),
        )
        .await;
    let attempts = attempts.lock().unwrap_or_else(|e| e.into_inner());
    (result, summarize(provider, model, &attempts))
}

/// The gateway executor polls the native stream within `capture`. Keep one
/// snapshot per attempt, merging incremental counters instead of summing frames.
pub(super) fn observe(model: &str, stream: EventStream) -> EventStream {
    let open = || Attempt {
        model: model.to_owned(),
        ..Default::default()
    };
    let Ok(attempts) = ATTEMPTS.try_with(Arc::clone) else {
        return stream;
    };
    let mut index = {
        let mut a = attempts.lock().unwrap_or_else(|e| e.into_inner());
        a.push(open());
        a.len() - 1
    };
    let requested = model.to_owned();
    let provider_for_live = LIVE_PROVIDER.try_with(Clone::clone).unwrap_or_default();
    let live = jcode_serverless::gateway::live_usage_reporter();
    let live_text = jcode_serverless::gateway::live_text_reporter();
    let report_live = move |provider: &str, a: &Attempt| {
        if let Some(live) = &live {
            let (input, output) = live_counts(provider, a);
            live(input, output);
        }
    };
    Box::pin(stream.inspect(move |event| {
        let Ok(event) = event else { return };
        if let (StreamEvent::TextDelta(text), Some(live_text)) = (event, &live_text) {
            live_text(text);
        }
        if let StreamEvent::TextDelta(text) | StreamEvent::ThinkingDelta(text) = event {
            let mut a = attempts.lock().unwrap_or_else(|e| e.into_inner());
            a[index].streamed_bytes += text.len() as u64;
            report_live(&provider_for_live, &a[index]);
            return;
        }
        if !matches!(
            event,
            StreamEvent::ResolvedModel { .. }
                | StreamEvent::TokenUsage { .. }
                | StreamEvent::RetryRollback { .. }
        ) {
            return;
        }
        {
            let mut a = attempts.lock().unwrap_or_else(|e| e.into_inner());
            let attempt = &mut a[index];
            match event {
                StreamEvent::ResolvedModel { model }
                    if !model.trim().is_empty()
                        && model.len() <= 256
                        && !model.chars().any(char::is_control) =>
                {
                    attempt.model = model.clone()
                }
                StreamEvent::TokenUsage {
                    input_tokens,
                    output_tokens,
                    cache_read_input_tokens,
                    cache_creation_input_tokens,
                } => {
                    attempt.input = input_tokens.or(attempt.input);
                    attempt.output = output_tokens.or(attempt.output);
                    attempt.read = cache_read_input_tokens.or(attempt.read);
                    attempt.write = cache_creation_input_tokens.or(attempt.write);
                }
                StreamEvent::RetryRollback { .. } => {
                    a.push(Attempt {
                        model: requested.clone(),
                        ..Default::default()
                    });
                    index = a.len() - 1;
                }
                _ => {}
            }
            report_live(&provider_for_live, &a[index]);
        }
    }))
}

/// The current request's live counters for the gateway progress poll.
fn live_counts(provider: &str, a: &Attempt) -> (Option<u64>, Option<u64>) {
    let input = a.input.map(|input| {
        crate::compaction::effective_context_tokens_from_usage(provider, input, a.read, a.write)
    });
    let estimate = (a.streamed_bytes > 0).then(|| a.streamed_bytes.div_ceil(4));
    let output = match (a.output, estimate) {
        (Some(real), Some(est)) => Some(real.max(est)),
        (real, est) => real.or(est),
    };
    (input, output)
}

fn summarize(provider: &str, model: &str, attempts: &[Attempt]) -> TurnUsage {
    let mut input_tokens = (!attempts.is_empty()).then_some(0u64);
    let mut output_tokens = input_tokens;
    let mut cost = (!attempts.is_empty()).then_some(0.0);
    for a in attempts {
        let prompt = a.input.map(|input| {
            crate::compaction::effective_context_tokens_from_usage(provider, input, a.read, a.write)
        });
        input_tokens = input_tokens.and_then(|n| n.checked_add(prompt?));
        output_tokens = output_tokens.and_then(|n| n.checked_add(a.output?));
        // API-equivalent list price, even for an OAuth/subscription account.
        let source = match provider {
            "anthropic" => Some("claude:api-key"),
            "openai" => Some("openai:api-key"),
            _ => None,
        };
        cost = cost.and_then(|total| {
            Some(
                total
                    + crate::provider::pricing::metered_usage_cost_usd(
                        source?,
                        &a.model,
                        a.input?,
                        a.output?,
                        a.read.unwrap_or(0),
                        a.write.unwrap_or(0),
                    )?,
            )
        });
    }
    TurnUsage {
        execution_env: None,
        execution_env_local: None,
        model: attempts.last().map_or(model, |a| &a.model).to_owned(),
        tokens: input_tokens.and_then(|n| n.checked_add(output_tokens?)),
        input_tokens,
        output_tokens,
        api_cost_usd: cost,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn usage(i: Option<u64>, o: Option<u64>, read: Option<u64>) -> StreamEvent {
        StreamEvent::TokenUsage {
            input_tokens: i,
            output_tokens: o,
            cache_read_input_tokens: read,
            cache_creation_input_tokens: None,
        }
    }
    async fn request(model: &str, events: Vec<StreamEvent>) {
        let stream = observe(
            model,
            Box::pin(futures::stream::iter(events.into_iter().map(Ok))),
        );
        tokio::spawn(stream.collect::<Vec<_>>()).await.unwrap();
    }
    #[tokio::test]
    async fn prices_final_observations_per_request_and_reports_resolved_model() {
        let (_, totals) = capture("anthropic", "requested", async {
            request(
                "requested",
                vec![
                    usage(Some(100), None, Some(20)),
                    usage(None, Some(3), None),
                    usage(None, Some(5), None),
                    StreamEvent::ResolvedModel {
                        model: "claude-sonnet-4-5".into(),
                    },
                ],
            )
            .await;
            request("claude-sonnet-4-5", vec![usage(Some(7), Some(1), None)]).await;
        })
        .await;
        assert_eq!(totals.model, "claude-sonnet-4-5");
        assert_eq!(
            (totals.input_tokens, totals.output_tokens),
            (Some(127), Some(6))
        );
        assert_eq!(totals.tokens, Some(133));
        assert!((totals.api_cost_usd.unwrap() - 0.000417).abs() < 1e-12);
    }
    #[tokio::test]
    async fn missing_usage_is_not_free_and_openai_cache_is_not_double_counted() {
        let (_, known) = capture(
            "openai",
            "gpt-4o-mini",
            request("gpt-4o-mini", vec![usage(Some(20), Some(4), Some(16))]),
        )
        .await;
        assert_eq!(known.tokens, Some(24));
        let (_, partial) = capture(
            "openai",
            "gpt-4o-mini",
            request(
                "gpt-4o-mini",
                vec![
                    usage(Some(20), None, None),
                    StreamEvent::RetryRollback { attempt: 1, max: 2 },
                    usage(Some(7), Some(1), None),
                ],
            ),
        )
        .await;
        assert_eq!(
            (partial.input_tokens, partial.output_tokens),
            (Some(27), None)
        );
        assert_eq!((partial.tokens, partial.api_cost_usd), (None, None));
    }
}
