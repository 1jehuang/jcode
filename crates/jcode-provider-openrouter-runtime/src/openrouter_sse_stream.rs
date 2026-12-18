use super::*;
use futures::Stream;
use jcode_provider_core::attempt_tracker::while_consumer_open;
use jcode_provider_openrouter::stream::OpenRouterStream;
use std::pin::Pin;

fn access_method(auth: &ProviderAuth, api_base: &str) -> jcode_provider_core::ServingAuth {
    use jcode_base::subscription_catalog::{DEFAULT_JCODE_API_BASE, JCODE_API_KEY_ENV};
    use jcode_provider_core::ServingAuth;
    match auth {
        ProviderAuth::None { .. } => ServingAuth::NoAuth,
        ProviderAuth::GrokCli { .. } => ServingAuth::Oidc,
        ProviderAuth::AzureEntra { .. } => ServingAuth::EntraId,
        ProviderAuth::AuthorizationBearer { label, .. }
        | ProviderAuth::HeaderValue { label, .. }
            if label == jcode_base::auth::muse::API_KEY_ENV
                || (label.eq_ignore_ascii_case(JCODE_API_KEY_ENV)
                    && api_base.trim_end_matches('/') == DEFAULT_JCODE_API_BASE) =>
        {
            ServingAuth::Subscription
        }
        ProviderAuth::AuthorizationBearer { .. } | ProviderAuth::HeaderValue { .. } => {
            ServingAuth::ApiKey
        }
    }
}

fn local_endpoint_troubleshooting_hint(api_base: &str, model: &str) -> &'static str {
    let lower = api_base.to_ascii_lowercase();
    if lower.contains("localhost:11434") || lower.contains("127.0.0.1:11434") {
        return "Ollama hint: make sure `ollama serve` is running, the model is installed with `ollama pull <model>`, and run jcode with an installed model, for example `jcode --provider ollama --model llama3.2 run 'hello'`. If replies ignore earlier turns, Ollama is truncating the prompt to its serving context: restart it with a larger window, e.g. `OLLAMA_CONTEXT_LENGTH=65536 ollama serve`.";
    }

    if lower.contains("localhost:1234") || lower.contains("127.0.0.1:1234") {
        return "LM Studio hint: start the Local Server in LM Studio, load a chat model, and run jcode with the exact model id shown by LM Studio's /v1/models endpoint.";
    }

    if lower.contains("localhost") || lower.contains("127.0.0.1") || lower.contains("[::1]") {
        return "Local endpoint hint: make sure the server is running, the base URL includes /v1, the selected model is loaded, and the server supports streaming POST /chat/completions.";
    }

    let _ = model;
    "Hint: check network connectivity, DNS/TLS, that the base URL includes the API version (usually /v1), and that the model exists on the provider."
}

const CREDIT_LIMIT_MESSAGE: &str = "this request requires more credits, or fewer max_tokens";

/// Hint for a request the server answered with an error status. The network
/// is working (a response came back), so connectivity advice would mislead:
/// point at the key, the account balance, or the model instead.
fn http_status_hint(status: u16, api_base: &str, model: &str, body: &str) -> &'static str {
    // Compatible endpoints disagree on the status for exhausted allowances.
    // In particular, Qwen returns 403 even when authentication succeeded.
    if matches!(status, 401 | 402 | 403 | 429) {
        let lower = body.to_ascii_lowercase();
        if is_exhausted_quota_error(&lower) {
            return "Hint: the provider reports that your quota is exhausted. Check usage in the provider dashboard, wait for your quota to reset, or switch models or providers with /model.";
        }
        if status == 402 && lower.contains(CREDIT_LIMIT_MESSAGE) {
            return "Hint: the requested output limit exceeds the available credits. Set JCODE_OPENROUTER_MAX_TOKENS to a smaller positive value, check the provider's credit balance, or switch models with /model.";
        }
    }
    let endpoint_hint = local_endpoint_troubleshooting_hint(api_base, model);
    let is_local = !endpoint_hint.starts_with("Hint: check network");
    match status {
        401 => {
            "Hint: authentication failed. Check that the API key or sign-in for this endpoint is present and current, or switch providers with /model."
        }
        403 => {
            "Hint: the provider denied access. Check whether your account or API key has permission to use this model and endpoint, or switch models with /model."
        }
        402 => {
            "Hint: the provider reported a billing limit. Check your credit balance and spending limits in the provider dashboard, or switch models or providers with /model."
        }
        // Local servers (Ollama, LM Studio) answer 404 for a model that is
        // not installed or loaded, which their own hint already explains.
        404 if !is_local => {
            "Hint: the endpoint or model was not found. Check that the base URL includes the API version (usually /v1) and that the model exists on the provider."
        }
        429 if !is_local => {
            "Hint: the provider rate limited the request (HTTP 429). Check the response headers and body above for the reason or retry window."
        }
        // The provider answered, so this is server-side overload or failure,
        // not connectivity (#1596). These are retried before surfacing.
        500..=599 if !is_local => {
            "Hint: the provider is overloaded or having a temporary server problem, not a network problem. jcode already retried; try again shortly or switch to another provider with /model."
        }
        _ => endpoint_hint,
    }
}

fn format_rate_limit_headers(headers: &reqwest::header::HeaderMap) -> Option<String> {
    let mut parts: Vec<String> = headers
        .iter()
        .filter_map(|(name, value)| {
            let key = name.as_str();
            let relevant = key.eq_ignore_ascii_case("retry-after")
                || key.starts_with("x-ratelimit")
                || key.starts_with("ratelimit")
                || key.eq_ignore_ascii_case("x-request-id")
                || key.eq_ignore_ascii_case("cf-ray");
            if !relevant {
                return None;
            }
            let Ok(val) = value.to_str() else {
                return None;
            };
            let val = val.trim();
            (!val.is_empty()).then(|| format!("{key}: {val}"))
        })
        .collect();
    if parts.is_empty() {
        return None;
    }
    parts.sort();
    Some(parts.join(", "))
}

// Only the official Chat Completions endpoint may replace its own implicit
// output limit. Explicit limits from the environment or extra_body always win.
fn can_adjust_default_limit(api_base: &str, request: &Value) -> bool {
    api_base == DEFAULT_API_BASE
        && request.get("stream").and_then(Value::as_bool) == Some(true)
        && ["max_tokens", "max_completion_tokens", "max_output_tokens"]
            .iter()
            .all(|key| request.get(*key).is_none())
}

/// Parse only OpenRouter's rejection of an oversized output reservation, not
/// arbitrary numbers in a billing error, echoed prompt, or streamed event.
fn affordable_output_limit(body: &str) -> Option<u32> {
    let Ok(response) = serde_json::from_str::<Value>(body) else {
        return None;
    };
    let error = response.get("error")?;
    if let Some(code) = error.get("code")
        && code != 402
        && code != "402"
    {
        return None;
    }
    let message = error.get("message")?.as_str()?.to_ascii_lowercase();
    let (requested, rest) = message
        .trim()
        .strip_prefix(CREDIT_LIMIT_MESSAGE)?
        .strip_prefix(". you requested up to ")?
        .split_once(" tokens, but can only afford ")?;
    let affordable = rest
        .split_once(". ")
        .map_or(rest, |(count, _)| count)
        .trim_end_matches('.');
    if !requested
        .bytes()
        .chain(affordable.bytes())
        .all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let (Ok(requested), Ok(affordable)) = (requested.parse::<u32>(), affordable.parse::<u32>())
    else {
        // Out-of-range reservations cannot authorize a retry.
        return None;
    };
    // Do not spend a tiny remaining allowance on a likely truncated answer,
    // or reserve a large fraction of a new account's balance on a first chat.
    (affordable >= 512 && affordable < requested).then_some(affordable.min(4096))
}

// ============================================================================
// SSE Stream Parser
// ============================================================================

#[expect(
    clippy::too_many_arguments,
    reason = "stream helpers thread transport, auth, request, event channel, and pin state explicitly"
)]
pub(super) async fn run_stream_with_retries(
    client: Client,
    api_base: String,
    auth: ProviderAuth,
    send_openrouter_headers: bool,
    http_header_overrides: HeaderMap,
    random_header_candidates: std::sync::Arc<std::collections::BTreeMap<String, Vec<String>>>,
    random_header_rotation: std::sync::Arc<
        std::sync::Mutex<jcode_base::provider_catalog::RandomHeaderRotation>,
    >,
    conversation_id: String,
    mut request: Value,
    azure_responses: bool,
    tx: mpsc::Sender<Result<StreamEvent>>,
    provider_pin: Arc<Mutex<Option<ProviderPin>>>,
    model: String,
    responses_api: bool,
    capability_scope_key: String,
) {
    // One modality retry: when the endpoint answers "this model cannot accept
    // image input" for a request that carried `image_url` parts, rewrite the
    // request with the images replaced by text markers and replay it once on
    // the SAME profile. This is the streaming twin of the failover-layer retry
    // in `MultiProvider::complete_with_failover`: HTTP errors surface here,
    // inside the async stream, because the stream handle is handed back before
    // the request is even sent.
    let mut image_modality_retry_available =
        jcode_provider_core::image_capability::request_contains_image_url_parts(&request);
    // Set by the inner replay loop when an attempt fails for a non-modality
    // (or after-partial-output) reason; consumed by the outer loop's
    // transient-vs-deterministic classification. Deferred-init: the only
    // read (`.take()` below) is always preceded by the assignment in the
    // same outer-loop iteration.
    let mut last_attempt_failure: Option<(anyhow::Error, bool, String)>;
    let mut last_error = None;
    let mut next_retry_delay = None;
    let config = jcode_base::config::config();
    let max_retries = config.provider.max_retries.max(1);
    let can_adjust_limit = max_retries > 1
        && !azure_responses
        && !responses_api
        && can_adjust_default_limit(&api_base, &request);
    let retry_backoff_cap =
        std::time::Duration::from_secs(config.provider.retry_backoff_cap_secs.max(1));

    // Outer loop: one iteration per user-visible retry attempt (config
    // max_retries). Replays happen inside the same `attempt` so the modality
    // retry never consumes one of the user's `max_retries` (with
    // `max_retries = 1` a `continue` would exit the loop and end the
    // stream silently).
    for attempt in 0..max_retries {
        if tx.is_closed() {
            return;
        }
        if attempt > 0 {
            let delay = jcode_provider_core::retry_after::retry_delay(
                attempt,
                RETRY_BASE_DELAY_MS,
                next_retry_delay.take(),
            )
            .min(retry_backoff_cap);
            if !jcode_provider_core::attempt_tracker::wait_to_retry(&tx, delay).await {
                return;
            }
            jcode_base::logging::info(&format!(
                "Retrying API request using {} (attempt {}/{})",
                auth.label(),
                attempt + 1,
                max_retries
            ));
        }

        // Modality replay is an inner loop: a request that carried image
        // parts may be rejected for the image modality and replayed once,
        // rewritten with text markers, on the same attempt slot. Doing it
        // with `continue` on the outer loop would silently swallow the
        // failure when `max_retries == 1`: the loop would exit with
        // `last_error` unset and the consumer would see an empty stream.
        loop {
            jcode_base::logging::info(&format!(
                "API stream attempt {}/{} over HTTPS transport (model: {}, endpoint: {}, auth: {})",
                attempt + 1,
                max_retries,
                model,
                api_base,
                auth.label()
            ));

            // Track whether this attempt streams replay-visible output so a
            // mid-stream transport fault can roll the partial output back on the
            // consumer before the retry replays the response from the top.
            let (attempt_tx, attempt_guard) =
                jcode_provider_core::attempt_tracker::track_attempt_output(tx.clone());

            // Retries use a fresh unpooled client: the fault that broke attempt N
            // (e.g. TLS BadRecordMac from a corrupting middlebox) may also have
            // poisoned other idle pooled connections opened through the same path,
            // so reusing the shared pool can fail identically. A fresh client
            // guarantees a brand-new TCP+TLS connection.
            let attempt_client = if attempt == 0 {
                client.clone()
            } else {
                jcode_provider_core::fresh_transport_client()
            };

            // Draw inside the replay loop so both outer retries and image-free
            // replays receive a fresh header selection.
            let attempt_headers = {
                let mut rotation = random_header_rotation
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                jcode_base::provider_catalog::effective_provider_http_header_overrides(
                    &http_header_overrides,
                    &random_header_candidates,
                    &mut rotation,
                )
            };
            match stream_response(
                attempt_client,
                api_base.clone(),
                auth.clone(),
                send_openrouter_headers,
                attempt_headers,
                &conversation_id,
                &mut request,
                can_adjust_limit && attempt == 0,
                azure_responses,
                attempt_tx,
                Arc::clone(&provider_pin),
                model.clone(),
                responses_api,
            )
            .await
            {
                Ok(()) => {
                    let _ = attempt_guard.finish().await;
                    return;
                }
                Err(e) => {
                    // Full anyhow chain ({:#}) so a `.context(...)`-wrapped transport
                    // cause (e.g. TLS BadRecordMac) is visible to the classifier.
                    let error_str = format!("{e:#}").to_lowercase();
                    let Some(saw_output) =
                        attempt_guard.finish_checked(&tx, Some(&error_str)).await
                    else {
                        return;
                    };
                    // Image-modality rejection: the endpoint is healthy, only the
                    // `image_url` parts are unsupported by this model. Checked
                    // BEFORE the transient-error classifier, which correctly
                    // classifies the HTTP 400 as a deterministic client error:
                    // here that is true for the pixel data, not for the request
                    // shape. Replay the same request once with images replaced
                    // by text markers, rolling back any metadata-only events
                    // (ResolvedModel) so the replayed request re-emits them.
                    if image_modality_retry_available
                        && jcode_provider_core::image_capability::error_indicates_image_rejection(
                            &error_str,
                        )
                    {
                        image_modality_retry_available = false;
                        // ResolvedModel (emitted for `response.created` on
                        // Responses routes) counts as replay-visible, so a
                        // rejection that arrives after it still must take this
                        // path: nothing rendered, and metadata alone must not
                        // block the image-free replay or the rejection record.
                        // Replay consumers discard events up to the attempt
                        // boundary via RetryRollback, so the metadata is
                        // re-emitted by the replayed request. (4837668191)
                        if saw_output {
                            let _ = tx
                                .send(Ok(StreamEvent::RetryRollback {
                                    attempt: attempt + 2,
                                    max: max_retries,
                                }))
                                .await;
                        }
                        jcode_provider_core::image_capability::record_image_input_rejection(
                            Some(&capability_scope_key),
                            &model,
                            &error_str,
                        );
                        jcode_base::logging::warn(&format!(
                            "Endpoint rejected image input for model {model}; \
                             retrying once with images replaced by text markers"
                        ));
                        request = jcode_provider_core::image_capability::filter_image_url_parts_from_request(
                            &request,
                        );
                        // Replay inside the same attempt slot: no sleep (the
                        // failure is deterministic, not transient), no extra
                        // attempt consumed.
                        continue;
                    }
                    // Errors after partial output skip the image-rejection
                    // path on purpose: the consumer already rendered the
                    // tokens, a silent rewrite would duplicate them.
                    last_attempt_failure = Some((e, saw_output, error_str));
                    break;
                }
            }
        }

        // The inner loop broke: either the failure was not a modality
        // rejection, or it came after partial output. Classify transient
        // vs deterministic here, on the last error observed.
        if let Some((e, saw_output, _)) = last_attempt_failure.take() {
            // A corrected POST is the last attempt, even if it encounters
            // a transport error after the provider started producing output.
            // The clamp inside `stream_response` sets `max_tokens` on the
            // request, so its presence marks an adjusted-limit attempt.
            let adjusted_limit = can_adjust_limit && request.get("max_tokens").is_some();
            if !adjusted_limit && retryable_stream_failure(&e) && attempt + 1 < max_retries {
                if saw_output {
                    // Partial output already reached the consumer; tell it
                    // to discard the partial attempt so the retried
                    // response replays cleanly instead of duplicating.
                    jcode_base::logging::warn(&format!(
                        "Transient API error after partial output; rolling back partial attempt and retrying: {}",
                        e
                    ));
                    let _ = tx
                        .send(Ok(StreamEvent::RetryRollback {
                            attempt: attempt + 2,
                            max: max_retries,
                        }))
                        .await;
                } else {
                    jcode_base::logging::info(&format!("Transient API error, will retry: {}", e));
                }
                next_retry_delay = jcode_provider_core::retry_after::retry_after_from_error(&e);
                last_error = Some(e);
                continue;
            }

            let _ = tx.send(Err(e)).await;
            return;
        }
    }

    if let Some(e) = last_error {
        let _ = tx
            .send(Err(anyhow::anyhow!(
                "Failed after {} retries: {}",
                max_retries,
                e
            )))
            .await;
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "stream helpers thread transport, auth, request, event channel, and pin state explicitly"
)]
async fn stream_response(
    client: Client,
    api_base: String,
    auth: ProviderAuth,
    send_openrouter_headers: bool,
    http_header_overrides: HeaderMap,
    conversation_id: &str,
    request: &mut Value,
    can_adjust_limit: bool,
    azure_responses: bool,
    tx: mpsc::Sender<Result<StreamEvent>>,
    provider_pin: Arc<Mutex<Option<ProviderPin>>>,
    model: String,
    responses_api: bool,
) -> Result<()> {
    use jcode_message_types::ConnectionPhase;
    let _ = tx
        .send(Ok(StreamEvent::ConnectionPhase {
            phase: ConnectionPhase::SendingRequest,
        }))
        .await;
    let connect_start = std::time::Instant::now();
    let stream_idle_timeout = jcode_base::provider::stream_idle_timeout();

    let route = if azure_responses || responses_api {
        "responses"
    } else {
        "chat/completions"
    };
    let request_kind = if azure_responses {
        "Azure OpenAI Responses"
    } else {
        "OpenAI-compatible chat"
    };
    let url = format!("{}/{}", api_base, route);
    let mut req = apply_kimi_coding_agent_headers(
        auth.apply(
            client
                .post(&url)
                .header("Content-Type", "application/json")
                .header("Accept-Encoding", "identity"),
        )
        .await?,
        &api_base,
        Some(&model),
    );

    if send_openrouter_headers {
        req = req
            .header("HTTP-Referer", "https://github.com/jcode")
            .header("X-Title", "jcode");
    }
    req = apply_opencode_session_header(req, &api_base, conversation_id);
    req = apply_grok_cli_turn_headers(req, &auth, &model, conversation_id);
    // Config-driven overrides apply last so they win over every built-in
    // header, including the kimi coding-agent User-Agent and the client's
    // default User-Agent.
    if !http_header_overrides.is_empty() {
        req = req.headers(http_header_overrides);
    }

    // Clone only headers and transport, before serializing the (possibly very
    // large) conversation. Taking this builder makes the correction single-use.
    let mut adjustment = can_adjust_limit.then(|| req.try_clone()).flatten();
    let response = loop {
        let send = jcode_provider_core::transport::send_with_initial_response_timeout(
            req.json(request),
            stream_idle_timeout,
        );
        // Auth above can persist rotated credentials. Cancel the network wait,
        // not the credential commit, if the request owner goes away.
        let Some(response) = while_consumer_open(&tx, send).await else {
            return Ok(());
        };
        let response = response.with_context(|| {
            let hint = if azure_responses {
                "Hint: check the Azure deployment and that the endpoint supports /openai/v1/responses."
            } else {
                local_endpoint_troubleshooting_hint(&api_base, &model)
            };
            format!(
                "Failed to send {request_kind} request\n  endpoint: {url}\n  model: {model}\n  auth: {}\n{hint}",
                auth.label()
            )
        })?;

        let connect_ms = connect_start.elapsed().as_millis();
        jcode_base::logging::info(&format!(
            "HTTP connection established in {}ms (status={})",
            connect_ms,
            response.status()
        ));

        if response.status().is_success() {
            break response;
        }
        let status = response.status();
        let same_endpoint = response.url().as_str() == url;
        let retry_after = jcode_provider_core::retry_after::retry_after(response.headers());
        let rate_limit_headers = if status.as_u16() == 429 {
            format_rate_limit_headers(response.headers())
        } else {
            None
        };
        let Some(body) = while_consumer_open(
            &tx,
            jcode_base::util::http_error_body(response, "HTTP error"),
        )
        .await
        else {
            return Ok(());
        };
        if status == reqwest::StatusCode::PAYMENT_REQUIRED
            && same_endpoint
            && retry_after.is_none()
            && let Some(retry) = adjustment.take()
            && let Some(limit) = affordable_output_limit(&body)
            && jcode_provider_core::recovery::turn_stop(&body).is_none()
            && !tx.is_closed()
        {
            jcode_base::logging::info(&format!(
                "OpenRouter declined the default output limit, retrying once with max_tokens={limit}"
            ));
            request["max_tokens"] = Value::from(limit);
            req = retry;
            continue;
        }
        let hint = if azure_responses && !matches!(status.as_u16(), 401..=403 | 429 | 500..=599) {
            "Hint: check the Azure deployment and that the endpoint supports /openai/v1/responses."
        } else {
            http_status_hint(status.as_u16(), &api_base, &model, &body)
        };
        let headers_line = match rate_limit_headers {
            Some(hdrs) => format!("\n  headers: {hdrs}"),
            None => String::new(),
        };
        return Err(jcode_provider_core::retry_after::error_with_retry_after(
            format!(
                "{request_kind} request failed\n  endpoint: {}\n  model: {}\n  auth: {}\n  status: {}{}\n  response: {}\n{}",
                url,
                model,
                auth.label(),
                status,
                headers_line,
                body,
                hint
            ),
            retry_after,
        ));
    };

    // Use the resolved auth for this exact POST. Looking up the profile or
    // environment again could report a later edit or a different session.
    if tx
        .send(Ok(StreamEvent::ServingRoute {
            model: request["model"].as_str().unwrap_or(&model).to_owned(),
            auth_method: access_method(&auth, &api_base),
        }))
        .await
        .is_err()
    {
        return Ok(());
    }
    let _ = tx
        .send(Ok(StreamEvent::ConnectionPhase {
            phase: ConnectionPhase::WaitingForResponse,
        }))
        .await;

    let mut stream: Pin<Box<dyn Stream<Item = Result<StreamEvent>> + Send>> = if azure_responses {
        Box::pin(jcode_provider_openai::stream::OpenAIResponsesStream::new(
            response.bytes_stream(),
        ))
    } else if responses_api {
        Box::pin(super::opencode_go_responses::ResponsesStream::new(
            response.bytes_stream(),
        ))
    } else {
        Box::pin(OpenRouterStream::new(
            response.bytes_stream(),
            model.clone(),
            provider_pin,
        ))
    };

    // Idle timeout between streamed chunks. Configurable so slow reasoning
    // models (e.g. DeepSeek) that think silently for minutes before emitting
    // tokens don't trip a premature timeout (issue #196). Resolved from
    // `[provider] stream_idle_timeout_secs` / `JCODE_STREAM_IDLE_TIMEOUT_SECS`,
    // defaulting to 180s. Shared with the native provider paths (issue #434).
    let idle_timeout_secs = stream_idle_timeout.as_secs();

    let mut saw_message_end = false;
    loop {
        let Some(next) = while_consumer_open(
            &tx,
            tokio::time::timeout(stream_idle_timeout, stream.next()),
        )
        .await
        else {
            return Ok(());
        };
        let event = match next {
            Ok(Some(Ok(event))) => event,
            Ok(Some(Err(e))) => anyhow::bail!(
                "OpenAI-compatible stream error\n  endpoint: {}\n  model: {}\n  auth: {}\n  error: {:#}",
                url,
                model,
                auth.label(),
                e
            ),
            Ok(None) => break, // stream ended normally
            Err(_) => {
                jcode_base::logging::warn(&format!(
                    "OpenRouter SSE stream timed out (no data for {}s)",
                    idle_timeout_secs
                ));
                anyhow::bail!(
                    "OpenAI-compatible stream timeout\n  endpoint: {}\n  model: {}\n  auth: {}\n  timeout: no data received for {} seconds\n{}",
                    url,
                    model,
                    auth.label(),
                    idle_timeout_secs,
                    local_endpoint_troubleshooting_hint(&api_base, &model)
                );
            }
        };
        if azure_responses {
            if let StreamEvent::Error {
                message,
                retry_after_secs,
            } = &event
            {
                return Err(azure_response_failure(message, *retry_after_secs));
            }
            if matches!(event, StreamEvent::MessageEnd { .. }) {
                saw_message_end = true;
            }
        } else if let StreamEvent::Error { message, .. } = &event {
            // A 200-status SSE `error` event saying the model rejects images
            // must reach the attempt loop's modality recovery, not be
            // forwarded and swallowed: forwarding made stream_response return
            // Ok(()) with the rejection neither recorded nor retried, so the
            // turn failed and every later turn repeated the same rejected
            // request. Return it as an error so the outer loop classifies it
            // (image rejection, no output yet) and replays once with images
            // filtered. Any other in-stream error stays forwarded: the
            // consumer surfaces it after the stream closes, as before.
            if jcode_provider_core::image_capability::error_indicates_image_rejection(message) {
                return Err(anyhow::anyhow!(
                    "OpenAI-compatible stream reported an image-modality rejection
  endpoint: {}
  model: {}
  auth: {}
  error: {}",
                    url,
                    model,
                    auth.label(),
                    message
                ));
            }
        }
        let failed = matches!(event, StreamEvent::Error { .. });
        if tx.send(Ok(event)).await.is_err() || failed {
            return Ok(());
        }
        if saw_message_end {
            break;
        }
    }

    if azure_responses && !saw_message_end {
        return Err(anyhow::Error::new(AzureResponseFailure {
            retryable: true,
            source: anyhow::anyhow!(
                "Azure OpenAI Responses stream ended before response.completed"
            ),
        }));
    }

    Ok(())
}

/// An Azure protocol failure is not necessarily a transient transport failure.
/// Keep its retry decision separate from the legacy string classifier, and
/// retain the shared retry-hint error as a source for deadline extraction.
#[derive(Debug)]
struct AzureResponseFailure {
    retryable: bool,
    source: anyhow::Error,
}

impl std::fmt::Display for AzureResponseFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.source, formatter)
    }
}

impl std::error::Error for AzureResponseFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

fn retryable_stream_failure(error: &anyhow::Error) -> bool {
    let lower = format!("{error:#}").to_ascii_lowercase();
    if jcode_provider_core::recovery::turn_stop_lowercase(&lower).is_some() {
        return false;
    }
    if let Some(failure) = error.downcast_ref::<AzureResponseFailure>() {
        return failure.retryable;
    }
    // Preserve the existing classifier and full transport context for every
    // non-Azure failure, including HTTP errors and reqwest body errors.
    is_retryable_error(&lower)
}

fn azure_response_failure(message: &str, retry_after_secs: Option<u64>) -> anyhow::Error {
    let lower = message.to_ascii_lowercase();
    // The shared Responses parser preserves error type/code in the message.
    // Permanent failures must win even if their prose mentions a timeout or
    // overload, or the server supplies a retry hint.
    let permanent = [
        "invalid_request",
        "invalid_argument",
        "content_filter",
        "content_policy",
        "authentication",
        "permission_denied",
        "insufficient_quota",
        "billing",
        "unauthorized",
        "forbidden",
        "model_not_found",
        "deployment_not_found",
        "tool argument snapshot differs",
    ]
    .iter()
    .any(|marker| lower.contains(marker));
    let transient = [
        "rate_limit",
        "rate limit",
        "server_error",
        "internal_error",
        "internal server error",
        "service_unavailable",
        "overloaded",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
        || jcode_provider_core::is_transient_transport_error(&lower);
    let retry_after = retry_after_secs.and_then(|seconds| {
        jcode_provider_core::retry_after::retry_after_body(
            &serde_json::json!({"retry_after_seconds": seconds}).to_string(),
        )
    });
    anyhow::Error::new(AzureResponseFailure {
        retryable: !permanent && (transient || retry_after.is_some()),
        source: jcode_provider_core::retry_after::error_with_retry_after(
            format!("Azure OpenAI Responses stream error: {message}"),
            retry_after,
        ),
    })
}

#[cfg(test)]
#[path = "azure_retry_tests.rs"]
mod azure_retry_tests;

#[cfg(test)]
#[path = "quota_tests.rs"]
mod quota_tests;

/// Extract the HTTP status code reported in a formatted provider error string.
///
/// Error strings produced in this module embed the status as `status: <code>`
/// (e.g. `status: 402 Payment Required`). The input may be lowercased before
/// it reaches here, so matching is case-insensitive.
fn parsed_http_status(error_str: &str) -> Option<u16> {
    let lower = error_str.to_ascii_lowercase();
    let idx = lower.find("status:")?;
    let rest = lower[idx + "status:".len()..].trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.len() == 3 {
        digits.parse().ok()
    } else {
        None
    }
}

/// Whether a lowercased response says the account's allowance is used up,
/// as opposed to asking the client to slow down.
fn is_exhausted_quota_error(error_str: &str) -> bool {
    [
        "freeusagelimiterror",
        "free usage limit",
        "insufficient_quota",
        "insufficient quota",
        "quota exhausted",
        "quota has been exhausted",
        "exceeded your current quota",
        "billing_hard_limit_reached",
    ]
    .iter()
    .any(|marker| error_str.contains(marker))
}

fn is_retryable_error(error_str: &str) -> bool {
    // Explicit non-retryable HTTP statuses take precedence over the loose
    // substring heuristics below. These are deterministic client-side failures
    // (auth, billing, malformed request) where retrying is futile and just
    // burns time/credits. 429 (rate limit) is classified explicitly so it does
    // not depend on provider-specific body wording.
    match parsed_http_status(error_str) {
        Some(400 | 401 | 402 | 403 | 404 | 405 | 406 | 422) => return false,
        // 429 rate limit, and every 5xx: the server answered but is overloaded
        // or failing on its side. This includes non-standard codes such as the
        // 529 "overloaded" some OpenAI-compatible providers send (#1596).
        // A 429 that reports an exhausted allowance is not a rate limit: the
        // same request fails identically until the plan changes. Retrying it
        // left `jcode run` silent for minutes on a free-tier limit.
        Some(429) if is_exhausted_quota_error(error_str) || error_str.contains("billing") => {
            return false;
        }
        Some(429 | 500..=599) => return true,
        _ => {}
    }

    // A quota error embedded in a 200 SSE stream is never a cue to replay
    // output, even though the surrounding context says "stream error".
    if is_exhausted_quota_error(error_str) || error_str.contains(CREDIT_LIMIT_MESSAGE) {
        return false;
    }
    jcode_provider_core::is_transient_transport_error(error_str)
        || error_str.contains("stream error")
        || error_str.contains("eof")
        || error_str.contains("5")
            && (error_str.contains("50")
                || error_str.contains("502")
                || error_str.contains("503")
                || error_str.contains("504")
                || error_str.contains("internal server error"))
        || error_str.contains("overloaded")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_endpoint_hint_mentions_ollama_actions() {
        let hint = local_endpoint_troubleshooting_hint("http://localhost:11434/v1", "llama3.2");
        assert!(hint.contains("ollama serve"));
        assert!(hint.contains("ollama pull"));
        assert!(hint.contains("--provider ollama"));
    }

    #[test]
    fn local_endpoint_hint_mentions_lm_studio_server() {
        let hint = local_endpoint_troubleshooting_hint("http://127.0.0.1:1234/v1", "local-model");
        assert!(hint.contains("LM Studio"));
        assert!(hint.contains("Local Server"));
        assert!(hint.contains("/v1/models"));
    }

    /// #1596: an OpenAI-compatible provider answering 529 "heavy usage" (or
    /// any other 5xx) must be retried, not fail the turn on the first try.
    #[test]
    fn every_5xx_status_including_529_is_retryable() {
        let body = r#"data: {"error":{"message":"We're experiencing heavy usage right now, please try again in a moment.","type":"server_error"}}"#;
        for status in [
            "500 internal server error",
            "502 bad gateway",
            "503 service unavailable",
            "520 <unknown status code>",
            "529 <unknown status code>",
        ] {
            let err = format!(
                "openai-compatible chat request failed\n  endpoint: https://compat.example.test/v1/chat/completions\n  model: glm-5.3\n  auth: compat_api_key\n  status: {status}\n  response: {body}"
            )
            .to_lowercase();
            assert!(is_retryable_error(&err), "{status} must be retried");
        }
    }

    #[test]
    fn server_error_hint_points_at_provider_not_network() {
        let hint = http_status_hint(529, "https://compat.example.test/v1", "glm-5.3", "");
        assert!(hint.contains("overloaded"), "{hint}");
        assert!(!hint.contains("check network"), "{hint}");
    }

    #[test]
    fn parsed_http_status_extracts_code() {
        assert_eq!(
            parsed_http_status("status: 402 payment required"),
            Some(402)
        );
        assert_eq!(parsed_http_status("  status:404 not found"), Some(404));
        assert_eq!(parsed_http_status("no status here"), None);
        // Embedded numbers elsewhere must not be misread as a status.
        assert_eq!(parsed_http_status("you requested 65536 tokens"), None);
    }

    #[test]
    fn payment_required_is_not_retryable() {
        let err = "openai-compatible chat request failed\n  endpoint: \
            https://openrouter.ai/api/v1/chat/completions\n  model: openai/gpt-5.4\n  \
            auth: openrouter_api_key\n  status: 402 payment required\n  response: \
            {\"error\":{\"message\":\"this request requires more credits, or fewer \
            max_tokens. you requested up to 65536 tokens, but can only afford 34424\"}}";
        assert!(!is_retryable_error(err));
    }

    /// Field report: OpenCode Zen free models answer 429 FreeUsageLimitError.
    /// That was retried 8 times with backoff, so `jcode run` printed nothing.
    #[test]
    fn exhausted_quota_429_fails_fast_but_rate_limit_429_retries() {
        let quota = "openai-compatible chat request failed\n  status: 429 Too Many Requests\n  response: {\"type\":\"error\",\"error\":{\"type\":\"FreeUsageLimitError\",\"message\":\"Free usage limit reached.\"}}"
            .to_lowercase();
        assert!(!is_retryable_error(&quota));
        let openai = "status: 429 too many requests\n  response: {\"error\":{\"code\":\"insufficient_quota\"}}";
        assert!(!is_retryable_error(openai));
        let rate = "status: 429 too many requests\n  response: {\"error\":{\"message\":\"rate limit exceeded, retry in 2s\"}}";
        assert!(is_retryable_error(rate));
    }

    #[test]
    fn client_errors_are_not_retryable() {
        for status in [400u16, 401, 402, 403, 404, 405, 406, 422] {
            let err = format!("chat request failed\n  status: {status} client error");
            assert!(
                !is_retryable_error(&err),
                "status {status} should not be retryable"
            );
        }
    }

    #[test]
    fn server_errors_remain_retryable() {
        assert!(is_retryable_error(
            "chat request failed\n  status: 503 service unavailable"
        ));
        assert!(is_retryable_error(
            "chat request failed\n  status: 500 internal server error"
        ));
        // Provider overload messages should still be retried.
        assert!(is_retryable_error("overloaded"));
    }

    #[test]
    fn http_429_is_retryable_without_rate_limit_words_in_body() {
        assert!(is_retryable_error(
            "chat request failed\n  status: 429 unknown\n  response: {}"
        ));
    }

    /// A 402 means the server answered: the hint must name the billing limit,
    /// not send the user to check their network.
    #[test]
    fn status_hint_names_billing_for_402_not_network() {
        let hint = http_status_hint(402, "https://apiduck.servepics.com/v1", "glm-5.3", "");
        assert!(hint.contains("billing limit"), "{hint}");
        assert!(hint.contains("/model"), "{hint}");
        assert!(!hint.contains("network connectivity"), "{hint}");

        for status in [401u16, 403] {
            let hint = http_status_hint(status, "https://api.example.com/v1", "m", "");
            assert!(hint.contains("API key"), "{status}: {hint}");
            assert!(!hint.contains("network connectivity"), "{status}: {hint}");
        }
        assert!(http_status_hint(404, "https://api.example.com/v1", "m", "").contains("/v1"));
        // Local servers keep their own advice (e.g. `ollama pull` for a 404).
        assert!(
            http_status_hint(404, "http://localhost:11434/v1", "llama3.2", "")
                .contains("ollama pull")
        );
        // Server errors keep the endpoint-specific advice.
        assert!(
            http_status_hint(503, "http://localhost:11434/v1", "llama3.2", "")
                .contains("ollama serve")
        );
        let rate_hint = http_status_hint(429, "https://openrouter.ai/api/v1", "m", "");
        assert!(rate_hint.contains("429"), "{rate_hint}");
        assert!(!rate_hint.contains("network connectivity"), "{rate_hint}");
    }

    #[test]
    fn format_rate_limit_headers_keeps_relevant_headers_only() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("content-type", "application/json".parse().unwrap());
        headers.insert("retry-after", "15".parse().unwrap());
        headers.insert("x-ratelimit-remaining", "0".parse().unwrap());
        headers.insert("x-request-id", "req_123".parse().unwrap());
        let formatted = format_rate_limit_headers(&headers).expect("headers formatted");
        assert!(formatted.contains("retry-after: 15"), "{formatted}");
        assert!(
            formatted.contains("x-ratelimit-remaining: 0"),
            "{formatted}"
        );
        assert!(formatted.contains("x-request-id: req_123"), "{formatted}");
        assert!(!formatted.contains("content-type"), "{formatted}");
    }
}
