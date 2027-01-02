use super::*;
use futures::Stream;
use jcode_base::provider_activity::{self, AttemptUsage, UsageDestination};
use jcode_provider_core::ServingAuth;
use jcode_provider_core::attempt_tracker::while_consumer_open;
use jcode_provider_openrouter::stream::OpenRouterStream;
use std::pin::Pin;

impl OpenRouterProvider {
    pub(crate) fn usage_destination(&self, auth: &ProviderAuth) -> Option<UsageDestination> {
        let method = access_method(auth, &self.api_base);
        let id = self.profile_id.as_deref().unwrap_or("openai-compatible");
        if !matches!(method, ServingAuth::ApiKey | ServingAuth::EntraId)
            || provider_activity::subscription_profile(id)
            || (id == "zai" && self.api_base.contains("/coding/"))
            || jcode_base::model_pricing::api_base_is_local(&self.api_base)
        {
            return None;
        }
        let key = if self.builtin_azure {
            "azure-openai".to_owned()
        } else if self.supports_provider_features && self.profile_id.is_none() {
            "openrouter".to_owned()
        } else {
            provider_activity::profile_source_key(id)
        };
        Some(UsageDestination::ApiKey(key))
    }
}

fn access_method(auth: &ProviderAuth, api_base: &str) -> jcode_provider_core::ServingAuth {
    use jcode_base::subscription_catalog::{DEFAULT_JCODE_API_BASE, JCODE_API_KEY_ENV};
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
const MAX_COST_MESSAGE: &str = "this request's maximum cost exceeds your available credits. add credits, or lower max_tokens or prompt size.";
const INPUT_TOO_LARGE_HINT: &str = "Hint: the request body is too large for this endpoint. Shorten the prompt or send fewer or smaller attachments.";

/// Rejections that cannot be fixed by reserving fewer output tokens. In
/// particular, a safety refusal is not a reason to try a different route.
fn rejection_hint(lower: &str) -> Option<&'static str> {
    if lower.contains("content safety screening")
        || lower.contains("content_policy_violation")
        || lower.contains("content_filter")
    {
        return Some(
            "Hint: the provider's content safety screening rejected the input. Review the request against the provider's safety policy or contact its support team if this was unexpected.",
        );
    }
    if lower.contains("degraded function cannot be invoked") {
        return Some(
            "Hint: the provider reports that this model endpoint is degraded. Check the provider's service status and try again once it recovers.",
        );
    }
    if lower.contains("in_flight_budget_exhausted") || lower.contains("openrouter_in_flight_budget")
    {
        return Some(
            "Hint: other requests are using the provider's in-flight budget. Let active requests finish and observe the provider's Retry-After interval before trying again.",
        );
    }
    if lower.contains("prompt tokens limit exceeded") {
        return Some(
            "Hint: the input exceeds the provider's prompt token limit. Shorten the prompt or start a new session with less context and check the account's input limits.",
        );
    }
    if lower.contains("input too large")
        || lower.contains("input is too large")
        || lower.contains("request too large")
        || lower.contains("payload too large")
    {
        return Some(INPUT_TOO_LARGE_HINT);
    }
    if lower.contains("context_length_exceeded")
        || lower.contains("maximum context length")
        || lower.contains("prompt is too long")
        || lower.contains("prompt too long")
    {
        return Some(
            "Hint: the request exceeds the model's input or context limit. Shorten the prompt or start a new session with less context.",
        );
    }
    None
}

/// Hint for a request the server answered with an error status. The network
/// is working (a response came back), so connectivity advice would mislead:
/// point at the key, the account balance, or the model instead.
fn http_status_hint(status: u16, api_base: &str, model: &str, body: &str) -> &'static str {
    if status == 401
        && api_base.trim_end_matches('/')
            == jcode_base::subscription_catalog::DEFAULT_JCODE_API_BASE
    {
        return "Hint: Jcode rejected the account credential. Unset any stale JCODE_API_KEY in your shell, then run `jcode account login` and `jcode account status`. Do not share your key.";
    }
    let lower = body.to_ascii_lowercase();
    if let Some(hint) = rejection_hint(&lower) {
        return hint;
    }
    if status == 413 {
        return INPUT_TOO_LARGE_HINT;
    }
    // Compatible endpoints disagree on the status for exhausted allowances.
    // In particular, Qwen returns 403 even when authentication succeeded.
    if matches!(status, 401 | 402 | 403 | 429) {
        if is_exhausted_quota_error(&lower) {
            return "Hint: the provider reports that your quota is exhausted. Check usage in the provider dashboard, wait for your quota to reset, or switch models or providers with /model.";
        }
        if status == 402 && lower.contains(CREDIT_LIMIT_MESSAGE) {
            return "Hint: the requested output limit exceeds the available credits. Set JCODE_OPENROUTER_MAX_TOKENS to a smaller positive value, check the provider's credit balance, or switch models with /model.";
        }
        if status == 402 && lower.contains(MAX_COST_MESSAGE) {
            return "Hint: the request's maximum cost exceeds the available credits. Shorten the prompt, lower JCODE_OPENROUTER_MAX_TOKENS, or check your provider's credit balance and spending limits.";
        }
    }
    let endpoint_hint = local_endpoint_troubleshooting_hint(api_base, model);
    let is_local = !endpoint_hint.starts_with("Hint: check network");
    match status {
        400 | 422 => {
            "Hint: the provider rejected the request. Check that the model supports the supplied input, tools and request parameters."
        }
        401 => {
            "Hint: authentication failed. Check that the API key or sign-in for this endpoint is present and current, or switch providers with /model."
        }
        403 => {
            "Hint: the provider denied access. Check whether your account or API key has permission to use this model and endpoint, or switch models with /model."
        }
        402 => {
            "Hint: the provider reported a billing limit. Check your credit balance and spending limits in the provider dashboard, or switch models or providers with /model."
        }
        429 => {
            "Hint: the provider rate limited the request. Wait before trying again or switch models with /model."
        }
        // Local servers (Ollama, LM Studio) answer 404 for a model that is
        // not installed or loaded, which their own hint already explains.
        404 if !is_local => {
            "Hint: the endpoint or model was not found. Check that the base URL includes the API version (usually /v1) and that the model exists on the provider."
        }
        // The provider answered, so this is server-side overload or failure,
        // not connectivity (#1596). Retry policy is decided by the caller.
        500..=599 if !is_local => {
            "Hint: the provider may be overloaded or experiencing a temporary server problem. Check the provider's service status or choose another provider with /model."
        }
        _ => endpoint_hint,
    }
}

// Only the official Chat Completions endpoint may replace its own implicit
// output limit. Explicit limits from the environment or extra_body always win.
fn can_adjust_default_limit(api_base: &str, request: &Value) -> bool {
    api_base == DEFAULT_API_BASE
        && request.get("stream").and_then(Value::as_bool) == Some(true)
        && request.pointer("/reasoning/max_tokens").is_none()
        && request.pointer("/thinking/budget_tokens").is_none()
        && ["max_tokens", "max_completion_tokens", "max_output_tokens"]
            .iter()
            .all(|key| request.get(*key).is_none())
}

const MIN_USEFUL_OUTPUT: u32 = 512;

/// Only a pre-inference reservation rejection can authorize a corrected POST.
/// Do not accept mixed errors, output, usage or retry hints alongside it.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ReservationRejection {
    error: ReservationError,
    #[serde(rename = "user_id")]
    _user_id: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ReservationError {
    code: Option<Value>,
    message: String,
    #[serde(default)]
    metadata: ReservationMetadata,
}

#[derive(Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ReservationMetadata {
    reason: Option<String>,
    limit_source: Option<String>,
    remedy_hint: Option<String>,
    // The router itself refused the reservation, not a serving provider.
    #[serde(rename = "provider_name")]
    _provider_name: Option<()>,
    #[serde(default)]
    previous_errors: Vec<PreviousRejection>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PreviousRejection {
    code: u16,
    message: String,
}

fn reservation_error(body: &str) -> Option<ReservationError> {
    if jcode_provider_core::recovery::error_body_stop(body).is_some() {
        return None;
    }
    let Ok(ReservationRejection { error, .. }) = serde_json::from_str(body) else {
        // An unrecognized error must reach the caller, not authorize another POST.
        return None;
    };
    // Serde's struct decoder accepts positional arrays as well as objects.
    // Require named fields, even for every repeated rejection. Older numeric
    // quotes may omit the code but never supply a malformed or null one.
    if body.contains('[') || error.code.is_none() {
        let Ok(wire) = serde_json::from_str::<Value>(body) else {
            // Fail closed if the original field shapes cannot be verified.
            return None;
        };
        let fields = wire.get("error")?.as_object()?;
        if (error.code.is_none() && fields.contains_key("code"))
            || fields.get("metadata").is_some_and(|meta| !meta.is_object())
            || wire
                .pointer("/error/metadata/previous_errors")
                .and_then(Value::as_array)
                .is_some_and(|errors| !errors.iter().all(Value::is_object))
        {
            return None;
        }
    }
    Some(error)
}

/// Parse only OpenRouter's rejection of an oversized output reservation, not
/// arbitrary numbers in a billing error, echoed prompt, or streamed event.
fn affordable_output_limit(body: &str) -> Option<u32> {
    let error = reservation_error(body)?;
    let metadata = error.metadata;
    let message = error.message.to_ascii_lowercase();
    if rejection_hint(&message).is_some()
        || metadata.remedy_hint.as_deref().is_some_and(|hint| {
            let lower = hint.to_ascii_lowercase();
            rejection_hint(&lower).is_some() || lower.contains("retry-after")
        })
        || metadata
            .previous_errors
            .iter()
            .any(|previous| previous.code != 402 || previous.message != error.message)
    {
        return None;
    }
    if metadata.reason.is_some() {
        // This version gives no affordable count. Bound the otherwise uncapped
        // output at our existing minimum, not an inferred account allowance.
        // OpenRouter still enforces the full input cost and spending limits.
        return (error.code.as_ref()?.as_u64() == Some(402)
            && message == MAX_COST_MESSAGE
            && metadata.reason.as_deref() == Some("weight_exceeds_budget")
            && metadata.limit_source.as_deref() == Some("openrouter_credits"))
        .then_some(MIN_USEFUL_OUTPUT);
    }
    // Numeric quotes can also carry the router's credit source and a list of
    // identical prior refusals. A different source is not an output quote.
    if !matches!(
        metadata.limit_source.as_deref(),
        None | Some("openrouter_credits")
    ) {
        return None;
    }
    if let Some(code) = error.code
        && code != 402
        && code != "402"
    {
        return None;
    }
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
    (affordable >= MIN_USEFUL_OUTPUT && affordable < requested).then_some(affordable.min(4096))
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
    conversation_id: String,
    mut request: Value,
    azure_responses: bool,
    tx: mpsc::Sender<Result<StreamEvent>>,
    provider_pin: Arc<Mutex<Option<ProviderPin>>>,
    model: String,
    responses_api: bool,
    capability_scope_key: String,
    destination: Option<UsageDestination>,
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
    let mut last_attempt_failure: Option<(anyhow::Error, bool)>;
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

            let mut spend = AttemptUsage::new(
                destination.clone(),
                request["model"].as_str().unwrap_or(&model),
                request["service_tier"].as_str(),
            );
            let result = stream_response(
                attempt_client,
                api_base.clone(),
                auth.clone(),
                send_openrouter_headers,
                &conversation_id,
                &mut request,
                can_adjust_limit && attempt == 0,
                azure_responses,
                attempt_tx.clone(),
                Arc::clone(&provider_pin),
                model.clone(),
                responses_api,
                &mut spend,
            )
            .await;
            // A stream can end at EOF, on cancellation, or with a retryable
            // transport error after reporting real usage. Never carry it over.
            if let Some(receipt) = spend.finish().await {
                // Order an EOF/error receipt after this attempt's counters and
                // before the tracker can publish a rollback to its consumer.
                if attempt_tx.send(Ok(receipt)).await.is_err() {
                    jcode_base::logging::debug("Compatible receipt consumer disconnected");
                }
            }
            drop(attempt_tx);
            match result {
                Ok(()) => {
                    let _ = attempt_guard.finish().await;
                    return;
                }
                Err(e) => {
                    let Some(saw_output) = attempt_guard
                        .finish_checked(&tx, Some(&format!("{e:#}")))
                        .await
                    else {
                        return;
                    };
                    // Full anyhow chain ({:#}) so a `.context(...)`-wrapped transport
                    // cause (e.g. TLS BadRecordMac) is visible to the classifier.
                    let error_str = format!("{e:#}").to_lowercase();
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
                    last_attempt_failure = Some((e, saw_output));
                    break;
                }
            }
        }

        // The inner loop broke: either the failure was not a modality
        // rejection, or it came after partial output. Classify transient
        // vs deterministic here, on the last error observed.
        if let Some((e, saw_output)) = last_attempt_failure.take() {
            // A corrected POST is the last attempt, even if it encounters
            // a transport error after the provider started producing output.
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
    conversation_id: &str,
    request: &mut Value,
    can_adjust_limit: bool,
    azure_responses: bool,
    tx: mpsc::Sender<Result<StreamEvent>>,
    provider_pin: Arc<Mutex<Option<ProviderPin>>>,
    model: String,
    responses_api: bool,
    spend: &mut AttemptUsage,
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
    let url = endpoint_url(&api_base, route)?;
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
        let has_retry_after = response
            .headers()
            .contains_key(reqwest::header::RETRY_AFTER);
        let retry_after = jcode_provider_core::retry_after::retry_after(response.headers());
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
            && !has_retry_after
            && let Some(retry) = adjustment.take()
            && let Some(limit) = affordable_output_limit(&body)
            && !tx.is_closed()
        {
            jcode_base::logging::info(&format!(
                "OpenRouter declined the default output limit, retrying once with max_tokens={limit}"
            ));
            request["max_tokens"] = Value::from(limit);
            req = retry;
            continue;
        }
        let hint = if azure_responses
            && !matches!(status.as_u16(), 401..=403 | 413 | 429 | 500..=599)
        {
            "Hint: check the Azure deployment and that the endpoint supports /openai/v1/responses."
        } else {
            http_status_hint(status.as_u16(), &api_base, &model, &body)
        };
        return Err(jcode_provider_core::retry_after::error_with_retry_after(
            format!(
                "{request_kind} request failed\n  endpoint: {}\n  model: {}\n  auth: {}\n  status: {}\n  response: {}\n{}",
                url,
                model,
                auth.label(),
                status,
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
        spend.observe(&event);
        if matches!(
            event,
            StreamEvent::MessageEnd { .. } | StreamEvent::Error { .. }
        ) && let Some(receipt) = spend.finish().await
            && tx.send(Ok(receipt)).await.is_err()
        {
            return Ok(());
        }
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
    if rejection_hint(error_str).is_some() || error_str.contains(MAX_COST_MESSAGE) {
        return false;
    }
    // Explicit non-retryable HTTP statuses take precedence over the loose
    // substring heuristics below. These are deterministic client-side failures
    // (auth, billing, malformed request) where retrying is futile and just
    // burns time/credits. 429 (rate limit) is classified explicitly so it does
    // not depend on provider-specific body wording.
    match parsed_http_status(error_str) {
        Some(400 | 401 | 402 | 403 | 404 | 405 | 406 | 413 | 422) => return false,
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
    fn jcode_subscription_401_explains_overrides_only_for_the_account_endpoint() {
        let base = jcode_base::subscription_catalog::DEFAULT_JCODE_API_BASE;
        let body = "malformed API key";
        let hint = http_status_hint(401, base, "m", body);
        assert!(hint.contains("JCODE_API_KEY") && hint.contains("jcode account login"));
        assert!(!http_status_hint(402, base, "m", body).contains("JCODE_API_KEY"));
        assert!(
            !http_status_hint(401, "https://other.invalid/v1", "m", body).contains("JCODE_API_KEY")
        );
    }

    #[test]
    fn server_error_hint_points_at_provider_not_network() {
        let hint = http_status_hint(529, "https://compat.example.test/v1", "glm-5.3", "");
        assert!(hint.contains("overloaded"), "{hint}");
        assert!(!hint.contains("check network"), "{hint}");
        // This hint is constructed even on the first attempt with a budget of one.
        assert!(!hint.contains("already retried"), "{hint}");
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
    }
}
