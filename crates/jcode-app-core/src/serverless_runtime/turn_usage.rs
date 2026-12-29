//! Capture cumulative frames once per native provider request. Never infer usage
//! from relay-supplied messages, transcript size, or the last context window.
use super::native_transport::{Accepted, is_setup};
use crate::{message::StreamEvent, provider::EventStream};
use futures::StreamExt;
use jcode_provider_core::{SessionApiCost, SimpleCompletionUsage, VaultAccountRoute, usd_nanos};
use jcode_serverless::gateway::{
    ResponseUsage, TurnUsage, account_oauth_mode, live_api_cost_reporter, live_serving_reporter,
    valid_served_model,
};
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
    /// Keep display validation independent of per-attempt pricing.
    model: String,
    served_model: Option<String>,
    served_account: Option<String>,
    tier: Option<String>,
    usage: SimpleCompletionUsage,
    ttls: Option<crate::message::CacheWriteTtls>,
    /// Only reprice the changed attempt, not every previous tool round.
    api_cost: Option<SessionApiCost>,
    /// Streamed text/reasoning bytes, for a live output estimate before the
    /// provider reports its final output count. Never used for billing.
    streamed_bytes: u64,
}

pub(super) async fn capture<T>(
    provider: &str,
    model: &str,
    f: impl Future<Output = T>,
) -> (T, TurnUsage, Option<String>) {
    let attempts = Arc::default();
    let result = ATTEMPTS
        .scope(
            Arc::clone(&attempts),
            LIVE_PROVIDER.scope(provider.to_owned(), f),
        )
        .await;
    let attempts = attempts.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(report) = live_api_cost_reporter() {
        report(api_subtotal(provider, &attempts));
    }
    let account = attempts
        .last()
        .filter(|a| a.served_model.is_some())
        .and_then(|a| a.served_account.clone());
    (result, summarize(provider, model, &attempts), account)
}

/// The gateway executor polls the native stream within `capture`. Keep one
/// snapshot per attempt, merging incremental counters instead of summing frames.
pub(super) fn observe(
    requested: &str,
    route: Option<&VaultAccountRoute>,
    accepted: Accepted,
) -> EventStream {
    let Accepted { stream, model } = accepted;
    let Ok(attempts) = ATTEMPTS.try_with(Arc::clone) else {
        return stream;
    };
    let live_serving = live_serving_reporter(route, Some(&model));
    let requested = requested.to_owned();
    let account = route.map(|r| r.account_key.clone());
    let provider_for_live = LIVE_PROVIDER.try_with(Clone::clone).unwrap_or_default();
    let cost = live_api_cost_reporter();
    let report_cost = move |provider: &str, attempts: &mut [Attempt], index: usize| {
        attempts[index].api_cost = api_estimate(provider, &attempts[index]);
        if let Some(report) = &cost {
            report(api_subtotal(provider, attempts));
        }
    };
    let open = move |served_model: Option<String>| Attempt {
        model: served_model.clone().unwrap_or_else(|| requested.clone()),
        served_model,
        served_account: account.clone(),
        ..Default::default()
    };
    let mut index = {
        let mut a = attempts.lock().unwrap_or_else(|e| e.into_inner());
        a.push(open(Some(model)));
        let i = a.len() - 1;
        report_cost(&provider_for_live, &mut a, i);
        i
    };
    let mut retry_model = None::<String>;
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
        // A rollback starts another attempt on the same account. Do not
        // publish its setup (or the previous response's model) until accepted.
        if let Some(model) = retry_model.take_if(|_| {
            !is_setup(event)
                && !matches!(
                    event,
                    StreamEvent::RetryRollback { .. } | StreamEvent::Error { .. }
                )
        }) {
            let mut a = attempts.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(report) = &live_serving {
                report(&model);
            }
            a[index].served_model = Some(model);
            report_cost(&provider_for_live, &mut a, index);
        }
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
                | StreamEvent::ServiceTier { .. }
                | StreamEvent::CacheWriteTtls(_)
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
                    attempt.model.clone_from(model);
                    if valid_served_model(model) {
                        if let Some(pending) = &mut retry_model {
                            pending.clone_from(model);
                        } else {
                            attempt.served_model = Some(model.clone());
                            if let Some(report) = &live_serving {
                                report(model);
                            }
                        }
                    }
                }
                StreamEvent::ServiceTier { tier, .. }
                    if !tier.trim().is_empty() && tier != "auto" =>
                {
                    attempt.tier = Some(tier.clone());
                }
                StreamEvent::CacheWriteTtls(ttls) => attempt.ttls = Some(*ttls),
                StreamEvent::TokenUsage {
                    input_tokens,
                    output_tokens,
                    cache_read_input_tokens,
                    cache_creation_input_tokens,
                } => {
                    attempt.usage.observe_cumulative(
                        *input_tokens,
                        *output_tokens,
                        *cache_read_input_tokens,
                        *cache_creation_input_tokens,
                    );
                }
                StreamEvent::RetryRollback { .. } => {
                    let retry = open(None);
                    retry_model = Some(retry.model.clone());
                    a.push(retry);
                    index = a.len() - 1;
                }
                _ => {}
            }
            report_live(&provider_for_live, &a[index]);
            report_cost(&provider_for_live, &mut a, index);
        }
    }))
}

/// The current request's live counters for the gateway progress poll.
fn live_counts(provider: &str, a: &Attempt) -> (Option<u64>, Option<u64>) {
    let input = a.usage.prompt(provider).map(|p| p.context());
    let estimate = (a.streamed_bytes > 0).then(|| a.streamed_bytes.div_ceil(4));
    let output = match (a.usage.output_tokens, estimate) {
        (Some(real), Some(est)) => Some(real.max(est)),
        (real, est) => real.or(est),
    };
    (input, output)
}

// Do not scan backward: the final accepted attempt may be silent or sparse.
// The turn aggregate includes earlier requests and rolled-back attempts, but
// only the final response describes the client's current context window.
fn last_response(provider: &str, attempt: &Attempt) -> Option<ResponseUsage> {
    let inclusive = jcode_provider_core::input_includes_cache(provider)?;
    if !matches!(provider, "anthropic" | "openai")
        || !valid_served_model(attempt.served_model.as_deref()?)
        || attempt.usage.is_empty()
    {
        return None;
    }
    let [
        input_tokens,
        output_tokens,
        cache_read_input_tokens,
        cache_creation_input_tokens,
    ] = attempt.usage.counters();
    Some(ResponseUsage {
        input_tokens,
        output_tokens,
        cache_read_input_tokens,
        cache_creation_input_tokens,
        input_includes_cache: Some(inclusive),
    })
}

fn price(provider: &str, a: &Attempt, output: u64) -> Option<f64> {
    let source = match provider {
        "anthropic" => "claude:api-key",
        "openai" => "openai:api-key",
        _ => return None,
    };
    let prompt = a.usage.prompt(provider)?;
    prompt.checked_tokens()?;
    crate::provider::pricing::UsagePricing::resolve(source, &a.model, a.tier.as_deref())?
        .cost_for_report(prompt.input, output, prompt.read, prompt.write, a.ttls)
}

/// None means no metered attempt (OAuth or an unaccepted retry). A missing
/// identity or price is a coverage gap, not evidence that the call was free.
fn api_estimate(provider: &str, a: &Attempt) -> Option<SessionApiCost> {
    let model = a.served_model.as_deref()?;
    let oauth = a
        .served_account
        .as_deref()
        .map(|key| account_oauth_mode(provider, key));
    // An input-only snapshot can contribute a known prompt subtotal while
    // streaming. Never charge the byte-based output estimate in live_counts.
    let nanos = match oauth {
        Some(Ok(true)) => return None,
        Some(Ok(false)) if valid_served_model(model) && a.model == model => {
            price(provider, a, a.usage.output_tokens.unwrap_or(0)).and_then(usd_nanos)
        }
        // An unrecognized account or mismatched model leaves the cost partial.
        Some(Err(_)) | Some(Ok(false)) | None => None,
    };
    Some(SessionApiCost {
        nanos: nanos.unwrap_or(0),
        partial: nanos.is_none() || a.usage.output_tokens.is_none(),
    })
}

fn api_subtotal(provider: &str, attempts: &[Attempt]) -> SessionApiCost {
    let mut total = SessionApiCost {
        nanos: 0,
        partial: !matches!(provider, "anthropic" | "openai"),
    };
    for cost in attempts.iter().filter_map(|a| a.api_cost) {
        total.partial |= cost.partial;
        match total.nanos.checked_add(cost.nanos) {
            Some(nanos) => total.nanos = nanos,
            None => total.partial = true,
        }
    }
    total
}

fn summarize(provider: &str, model: &str, attempts: &[Attempt]) -> TurnUsage {
    let mut input_tokens = (!attempts.is_empty()).then_some(0u64);
    let mut output_tokens = input_tokens;
    let mut cost = (!attempts.is_empty()).then_some(0.0);
    for a in attempts {
        let prompt = a.usage.prompt(provider).and_then(|p| p.checked_tokens());
        input_tokens = input_tokens.and_then(|n| n.checked_add(prompt?));
        output_tokens = output_tokens.and_then(|n| n.checked_add(a.usage.output_tokens?));
        // API-equivalent list price, even for an OAuth/subscription account.
        cost = cost.and_then(|total| Some(total + price(provider, a, a.usage.output_tokens?)?));
    }
    TurnUsage {
        response_usage: attempts.last().and_then(|a| last_response(provider, a)),
        execution_env: None,
        execution_env_local: None,
        // A successful non-inference turn is not evidence that the requested
        // native model ran. Preserve the existing worker telemetry fallback.
        model: attempts
            .last()
            .and_then(|a| a.served_model.as_deref())
            .unwrap_or(if provider == "worker" { model } else { "" })
            .to_owned(),
        tokens: input_tokens.and_then(|n| n.checked_add(output_tokens?)),
        input_tokens,
        output_tokens,
        api_cost_usd: cost.filter(|value| value.is_finite()),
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
            None,
            Accepted {
                model: model.to_owned(),
                stream: Box::pin(futures::stream::iter(events.into_iter().map(Ok))),
            },
        );
        tokio::spawn(stream.collect::<Vec<_>>()).await.unwrap();
    }

    #[tokio::test]
    async fn api_cost_is_a_repriced_snapshot_of_only_the_accepted_key_attempts() {
        let model = "claude-sonnet-4-5";
        let stream = |account: &str, events: Vec<StreamEvent>| {
            observe(
                model,
                Some(&VaultAccountRoute {
                    account_key: account.into(),
                    ..Default::default()
                }),
                Accepted {
                    model: model.into(),
                    stream: Box::pin(futures::stream::iter(events.into_iter().map(Ok))),
                },
            )
        };
        let check = |nanos, partial| {
            ATTEMPTS.with(|attempts| {
                assert_eq!(
                    api_subtotal("anthropic", &attempts.lock().unwrap()),
                    SessionApiCost { nanos, partial }
                );
            })
        };
        let (_, totals, account) = capture("anthropic", model, async {
            stream("claude:work", vec![usage(Some(1000), Some(100), None)])
                .collect::<Vec<_>>()
                .await;
            check(0, false);
            let mut events = stream(
                "anthropic-api",
                vec![
                    usage(Some(100), None, Some(20)),
                    StreamEvent::TextDelta("unpriced text".repeat(100)),
                    usage(None, Some(5), None),
                    usage(None, Some(5), None),
                    StreamEvent::RetryRollback { attempt: 2, max: 2 },
                    usage(Some(7), Some(1), None),
                ],
            );
            for (nanos, partial) in [
                (306_000, true),
                (306_000, true),
                (381_000, false),
                (381_000, false),
                (381_000, false),
                (417_000, false),
            ] {
                events.next().await.unwrap().unwrap();
                check(nanos, partial);
            }
            stream("claude:other", vec![usage(Some(1000), Some(100), None)])
                .collect::<Vec<_>>()
                .await;
            check(417_000, false);
        })
        .await;
        assert_eq!(account.as_deref(), Some("claude:other"));
        // The independent all-account equivalent still includes both OAuth calls.
        assert_eq!(usd_nanos(totals.api_cost_usd.unwrap()), Some(9_417_000));

        let _ = capture("anthropic", model, async {
            request(model, vec![usage(Some(200), Some(100), None)]).await;
            check(0, true);
            stream("openai-api", vec![usage(Some(1000), Some(100), None)])
                .collect::<Vec<_>>()
                .await;
            check(0, true);
            stream("anthropic-api", vec![usage(Some(7), Some(1), None)])
                .collect::<Vec<_>>()
                .await;
            check(36_000, true);
            stream(
                "anthropic-api",
                vec![
                    StreamEvent::ResolvedModel {
                        model: "future-unpriced".into(),
                    },
                    usage(Some(200), Some(100), None),
                ],
            )
            .collect::<Vec<_>>()
            .await;
            check(36_000, true);
        })
        .await;
    }

    #[tokio::test]
    async fn serving_receipt_uses_only_the_coordinators_accepted_retry() {
        for (resolved, payload, expected) in [
            (None, true, "gpt-default"),
            (Some("not a model"), true, "gpt-default"),
            (Some("gpt-response"), true, "gpt-response"),
            (Some("failed-setup"), false, ""),
        ] {
            let (_, totals, account) = capture("openai", "route-alias", async {
                let route = VaultAccountRoute {
                    account_key: "openai-api".into(),
                    ..Default::default()
                };
                let mut events = vec![
                    StreamEvent::TextDelta("rolled back".into()),
                    StreamEvent::RetryRollback { attempt: 2, max: 2 },
                ];
                if let Some(model) = resolved {
                    events.push(StreamEvent::ResolvedModel {
                        model: model.into(),
                    });
                }
                if payload {
                    events.push(StreamEvent::TextDelta("answer".into()));
                } else {
                    events.push(StreamEvent::Error {
                        message: "rejected".into(),
                        retry_after_secs: None,
                    });
                }
                let accepted = Accepted {
                    model: "gpt-rolled-back".into(),
                    stream: Box::pin(futures::stream::iter(events.into_iter().map(Ok))),
                };
                let stream = observe("gpt-default", Some(&route), accepted);
                tokio::spawn(stream.collect::<Vec<_>>()).await.unwrap();
                // A newly spawned request does not inherit capture, even if
                // the provider fork shares its account health with the parent.
                tokio::spawn(request("worker-model", vec![usage(Some(7), Some(1), None)]))
                    .await
                    .unwrap();
            })
            .await;
            assert_eq!(totals.model, expected);
            assert_eq!(account.as_deref(), payload.then_some("openai-api"));
        }
    }

    #[tokio::test]
    async fn no_native_attempt_has_no_receipt_and_worker_telemetry_is_unchanged() {
        let (_, native, account) = capture("openai", "requested", async {}).await;
        assert!(native.model.is_empty() && account.is_none());
        let (_, worker, _) = capture("worker", "worker-model", async {}).await;
        assert_eq!(worker.model, "worker-model");
    }

    #[tokio::test]
    async fn prices_final_observations_per_request_and_reports_resolved_model() {
        let (_, totals, _) = capture("anthropic", "requested", async {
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
        assert_eq!(
            totals.response_usage,
            Some(ResponseUsage {
                input_tokens: Some(7),
                output_tokens: Some(1),
                input_includes_cache: Some(false),
                ..Default::default()
            })
        );
        assert!(
            serde_json::to_value(&totals)
                .unwrap()
                .get("response_usage")
                .is_none()
        );
        assert!((totals.api_cost_usd.unwrap() - 0.000417).abs() < 1e-12);
    }

    #[tokio::test]
    async fn receipt_uses_raw_counters_not_live_context_estimate_or_rolled_back_attempt() {
        let model = "claude-sonnet-4-5";
        let (_, totals, _) = capture(
            "anthropic",
            model,
            request(
                model,
                vec![
                    usage(Some(100), Some(5), Some(20)),
                    StreamEvent::RetryRollback { attempt: 2, max: 2 },
                    StreamEvent::TextDelta("large preview".repeat(32)),
                    usage(Some(7), Some(1), Some(20)),
                    usage(Some(0), Some(2), Some(3)),
                    usage(Some(6), Some(1), Some(200)),
                    StreamEvent::MessageEnd { stop_reason: None },
                    usage(None, Some(2), Some(0)),
                ],
            ),
        )
        .await;
        assert_eq!(totals.tokens, Some(134));
        assert_eq!(
            totals.response_usage,
            Some(ResponseUsage {
                input_tokens: Some(7),
                output_tokens: Some(2),
                cache_read_input_tokens: Some(0),
                input_includes_cache: Some(false),
                ..Default::default()
            })
        );

        for (last, expected) in [
            (StreamEvent::TextDelta("no counts".into()), None),
            (
                usage(None, Some(0), None),
                Some(ResponseUsage {
                    output_tokens: Some(0),
                    input_includes_cache: Some(true),
                    ..Default::default()
                }),
            ),
        ] {
            let (_, totals, _) = capture("openai", "gpt-4o-mini", async {
                request("gpt-4o-mini", vec![usage(Some(100), Some(7), Some(80))]).await;
                request("gpt-4o-mini", vec![last]).await;
            })
            .await;
            assert_eq!(totals.response_usage, expected);
            assert!(totals.tokens.is_none() && totals.api_cost_usd.is_none());
        }
    }

    #[tokio::test]
    async fn invalid_prompt_has_no_complete_turn_total_or_price() {
        for (provider, model, input) in [
            ("anthropic", "claude-sonnet-4-5", u64::MAX),
            ("openai", "gpt-4o-mini", 1),
        ] {
            let (_, totals, _) = capture(
                provider,
                model,
                request(model, vec![usage(Some(input), Some(0), Some(2))]),
            )
            .await;
            assert_eq!(totals.response_usage.unwrap().input_tokens, Some(input));
            assert!(totals.input_tokens.is_none() && totals.tokens.is_none());
            assert_eq!(totals.api_cost_usd, None);
        }
    }
    #[tokio::test]
    async fn actual_write_ttls_count_once_and_missing_breakdown_is_not_free() {
        for (five_minutes, known) in [(Some(10), true), (Some(3), false), (None, false)] {
            let (_, totals, _) = capture("anthropic", "alias", async {
                let mut events = Vec::new();
                if let Some(five_minutes) = five_minutes {
                    events.push(StreamEvent::CacheWriteTtls(
                        crate::message::CacheWriteTtls {
                            five_minutes,
                            one_hour: 20,
                        },
                    ));
                }
                events.push(StreamEvent::TokenUsage {
                    input_tokens: Some(100),
                    output_tokens: Some(5),
                    cache_read_input_tokens: Some(20),
                    cache_creation_input_tokens: Some(30),
                });
                request("claude-sonnet-4-5", events).await;
            })
            .await;
            assert_eq!(totals.tokens, Some(155));
            if known {
                assert!((totals.api_cost_usd.unwrap() - 0.0005385).abs() < 1e-12);
            } else {
                assert_eq!(totals.api_cost_usd, None);
            }
        }
    }

    #[tokio::test]
    async fn accepted_model_and_granted_speed_are_priced_per_request() {
        let (_, totals, _) = capture("openai", "unpriced-alias", async {
            let events = vec![
                StreamEvent::ServiceTier {
                    tier: "priority".into(),
                    requested: None,
                },
                StreamEvent::TokenUsage {
                    input_tokens: Some(272_001),
                    output_tokens: Some(1_000),
                    cache_read_input_tokens: Some(250_000),
                    cache_creation_input_tokens: Some(20_000),
                },
            ];
            let _ = observe(
                "alias",
                None,
                Accepted {
                    model: "gpt-6.3-astra".into(),
                    stream: Box::pin(futures::stream::iter(events.into_iter().map(Ok))),
                },
            )
            .collect::<Vec<_>>()
            .await;
            request("gpt-6.3-astra", vec![usage(Some(100_000), Some(0), None)]).await;
        })
        .await;
        assert_eq!(totals.tokens, Some(373_001));
        assert!((totals.api_cost_usd.unwrap() - 2.184032).abs() < 1e-10);
    }

    #[tokio::test]
    async fn missing_usage_is_not_free_and_openai_cache_is_not_double_counted() {
        let (_, known, _) = capture(
            "openai",
            "gpt-4o-mini",
            request("gpt-4o-mini", vec![usage(Some(20), Some(4), Some(16))]),
        )
        .await;
        assert_eq!(known.tokens, Some(24));
        let (_, partial, _) = capture(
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
