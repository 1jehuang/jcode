use super::*;

#[derive(Clone, Copy)]
pub(crate) struct TenantHttp<'a> {
    pub(crate) endpoint: &'a str,
    pub(crate) fallbacks:
        &'a std::sync::RwLock<jcode_base::provider::external::TenantNativeFallbacks>,
    /// Selected by the local, opt-in plan ladder, never by the SSE payload.
    pub(crate) plan_model: Option<&'static str>,
}

pub(crate) async fn stream_response(
    credential_mode: OpenAICredentialMode,
    client: Client,
    credentials: Arc<RwLock<CachedCredentials>>,
    account_label: Option<jcode_provider_core::AccountPin>,
    request: &Value,
    initial_status_detail: String,
    tx: mpsc::Sender<Result<StreamEvent>>,
) -> Result<(), OpenAIStreamFailure> {
    stream_response_explicit(
        client,
        credentials,
        (credential_mode, account_label),
        request,
        initial_status_detail,
        tx,
        None,
        None,
        None,
    )
    .await
}

/// The tenant variant shares the complete native HTTP parser but does not read
/// saved credentials, account quota state, or persist model/usage caches.
#[expect(
    clippy::too_many_arguments,
    reason = "explicit tenant and turn-local media binding"
)]
pub(crate) async fn stream_response_explicit(
    client: Client,
    credentials: Arc<RwLock<CachedCredentials>>,
    (credential_mode, account_label): (
        OpenAICredentialMode,
        Option<jcode_provider_core::AccountPin>,
    ),
    request: &Value,
    initial_status_detail: String,
    tx: mpsc::Sender<Result<StreamEvent>>,
    tenant: Option<TenantHttp<'_>>,
    video: Option<&video::Turn>,
    mut persistent_fallback: Option<persistent_reasoning::Fallback>,
) -> Result<(), OpenAIStreamFailure> {
    let mut current = std::borrow::Cow::Borrowed(request);
    let mut detail = initial_status_detail;
    let mut repaired_persistent = false;
    let mut exchange = video
        .filter(|v| !v.preview)
        .map(|_| video::Exchange::default());
    if let Some(turn) = video.filter(|v| v.preview) {
        emit_status_detail(&tx, "Preparing video previews on the submitting computer").await;
        let Some(rendered) = while_consumer_open(&tx, turn.render_preview(current.to_mut())).await
        else {
            return Ok(());
        };
        // Report only actual outcomes. A mixed request can have both.
        let preview = rendered?;
        if preview.sampled {
            emit_status_detail(&tx, video::PREVIEW).await;
        }
        if preview.omitted {
            emit_status_detail(&tx, video::PREVIEW_OMITTED).await;
        }
    }
    loop {
        let mut round = Round {
            tenant,
            // Local requests have their own retry owner. Video previews and
            // continuations can do work invisible to the agent's event loop.
            allow_draft_eof: tenant.is_some() && video.is_none(),
            repaired_persistent,
            video: exchange.as_mut(),
            persistent_fallback: persistent_fallback.as_ref(),
            persistent_rejection: None,
        };
        stream_one(
            client.clone(),
            Arc::clone(&credentials),
            (credential_mode, account_label.clone()),
            &current,
            detail,
            tx.clone(),
            &mut round,
        )
        .await?;
        // Consume permission on the first round even on success. A subsequent
        // video continuation already has provider output and must not replay.
        if let (Some(reason), Some(fallback)) =
            (round.persistent_rejection, persistent_fallback.take())
        {
            fallback.apply(current.to_mut());
            repaired_persistent = true;
            // The rejected request did not write a cache entry. Replace its
            // observation with the actual retry, which strips timing items and
            // changes the tool list. Only this exceptional path needs to rehash.
            if tenant.is_none()
                && video.is_none()
                && let Some(input) = current["input"].as_array()
            {
                use jcode_provider_core::fingerprint::stable_hash_json;
                let wire = jcode_message_types::cache::WireInput {
                    system: current.get("instructions").map(stable_hash_json),
                    tools: current.get("tools").map(stable_hash_json),
                    items: persistent_ws_input_item_hashes(input),
                };
                if tx
                    .send(Ok(StreamEvent::CacheObservation(CacheObservation::Input(
                        wire,
                    ))))
                    .await
                    .is_err()
                {
                    return Ok(());
                }
            }
            detail = format!("Persistent unavailable: {reason}. Retrying at Max.");
            continue;
        }
        let (Some(turn), Some(state)) = (video, exchange.as_mut()) else {
            break;
        };
        if state.pending.is_none() || tx.is_closed() {
            break;
        }
        emit_status_detail(&tx, "Reading video on the submitting client").await;
        let Some(result) = while_consumer_open(&tx, state.append(turn, current.to_mut())).await
        else {
            break;
        };
        result?;
        detail = "Continuing OpenAI video analysis".into();
    }
    Ok(())
}

struct Round<'a> {
    tenant: Option<TenantHttp<'a>>,
    allow_draft_eof: bool,
    repaired_persistent: bool,
    video: Option<&'a mut video::Exchange>,
    persistent_fallback: Option<&'a persistent_reasoning::Fallback>,
    persistent_rejection: Option<&'static str>,
}

async fn stream_one(
    client: Client,
    credentials: Arc<RwLock<CachedCredentials>>,
    (credential_mode, account_label): (
        OpenAICredentialMode,
        Option<jcode_provider_core::AccountPin>,
    ),
    request: &Value,
    initial_status_detail: String,
    tx: mpsc::Sender<Result<StreamEvent>>,
    round: &mut Round<'_>,
) -> Result<(), OpenAIStreamFailure> {
    let tenant_endpoint = round.tenant.map(|http| http.endpoint);
    let tenant = tenant_endpoint.is_some();
    use jcode_message_types::ConnectionPhase;
    let requested_tier = request
        .get("service_tier")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let request_model = openai_request_model(request);
    let stream_started_at = Instant::now();
    log_openai_stream_lifecycle(
        jcode_base::logging::LogLevel::Info,
        "https_request_start",
        vec![
            ("model", request_model.clone()),
            ("transport", "https".to_string()),
        ],
    );
    let (usage_diag, usage_exhausted) = if tenant {
        ("tenant".to_string(), false)
    } else {
        serving_account_diag(&*credentials.read().await)
    };
    jcode_base::logging::info(&format!(
        "OpenAI limit diag: starting fresh HTTPS request usage=({usage_diag})"
    ));
    emit_status_detail(&tx, initial_status_detail).await;
    emit_connection_phase(&tx, ConnectionPhase::Authenticating).await;
    if tx.is_closed() {
        return Ok(());
    }
    let access_token = if tenant {
        credentials.read().await.access_token.clone()
    } else {
        openai_access_token(credential_mode, account_label.clone(), &credentials).await?
    };
    if tx.is_closed() {
        return Ok(());
    }
    let creds = credentials.read().await;
    // Account switching can race token refresh. Never combine an old bearer
    // with a new account header or attribute that request to the new account.
    if access_token != creds.access_token {
        return Err(OpenAIStreamFailure::Other(anyhow::anyhow!(
            "OpenAI credentials changed before request, retrying"
        )));
    }
    let mut usage_recorder = (!tenant).then(|| UsageRecorder::capture(&creds, request));
    let is_chatgpt_mode = !creds.refresh_token.is_empty() || creds.id_token.is_some();
    if is_chatgpt_mode && round.video.is_some() {
        return Err(OpenAIStreamFailure::Other(anyhow::anyhow!(
            "OpenAI account mode changed during a video read. Retry the request."
        )));
    }
    let catalog_scope = if tenant {
        String::new()
    } else {
        OpenAIProvider::catalog_scope_for(&creds)
    };
    let url = tenant_endpoint
        .map(str::to_owned)
        .unwrap_or_else(|| OpenAIProvider::responses_url(&creds));
    let account_id = creds.account_id.clone();
    drop(creds);

    let builder = response_http_request(
        &client,
        &url,
        &access_token,
        is_chatgpt_mode,
        account_id.as_deref(),
        request.get("prompt_cache_key").and_then(Value::as_str),
        request.get("model").and_then(Value::as_str),
        request.get("service_tier").and_then(Value::as_str),
    );

    emit_connection_phase(&tx, ConnectionPhase::SendingRequest).await;
    let connect_start = std::time::Instant::now();
    let idle_timeout = if tenant {
        Duration::from_secs(300)
    } else {
        effective_https_idle_timeout(request)
    };
    let builder = jcode_provider_core::request_compression::json_body(
        builder,
        &url,
        request,
        if tenant {
            jcode_provider_core::request_compression::CompressionMode::Off
        } else {
            jcode_base::provider::request_compression_mode()
        },
    )
    .map_err(OpenAIStreamFailure::Other)?;

    let response = while_consumer_open(
        &tx,
        jcode_provider_core::transport::send_with_initial_response_timeout(builder, idle_timeout),
    )
    .await;
    let Some(response) = response else {
        return Ok(());
    };
    let response = response
        .context("Failed to send request to OpenAI API")
        .map_err(OpenAIStreamFailure::Other)?;

    let connect_ms = connect_start.elapsed().as_millis();
    jcode_base::logging::info(&format!(
        "HTTP connection established in {}ms (status={})",
        connect_ms,
        response.status()
    ));
    // Correlation ids let a stalled request be looked up provider-side
    // without logging any content (issue #1759). Carried into every later
    // lifecycle event for this stream.
    let response_ids = reqwest_header_fields(response.headers());
    let mut connected_fields = vec![
        ("model", request_model.clone()),
        ("status", response.status().as_u16().to_string()),
        ("connect_ms", connect_ms.to_string()),
    ];
    connected_fields.extend(response_ids.iter().cloned());
    log_openai_stream_lifecycle(
        jcode_base::logging::LogLevel::Info,
        "https_connected",
        connected_fields,
    );
    if response.status().is_success() && usage_exhausted {
        jcode_base::logging::warn(&format!(
            "OpenAI limit diag: fresh HTTPS request accepted while the serving account's usage indicates exhausted usage=({usage_diag})"
        ));
    }

    if !response.status().is_success() {
        let status = response.status();
        let retry_after = jcode_provider_core::retry_after::retry_after(response.headers());

        let Some(body) = while_consumer_open(
            &tx,
            jcode_base::util::http_error_body(response, "HTTP error"),
        )
        .await
        else {
            return Ok(());
        };
        // A stop can be in a sibling detail field that quota formatting or
        // request-shape recovery would discard. Never turn it into a retry.
        if let Some(stop) = jcode_provider_core::recovery::error_body_stop(&body) {
            return Err(OpenAIStreamFailure::Other(anyhow::anyhow!(
                "{} OpenAI API error {status}: {body}",
                stop.marker()
            )));
        }
        let retry_after =
            retry_after.or_else(|| jcode_provider_core::retry_after::retry_after_body(&body));
        log_openai_stream_lifecycle(
            jcode_base::logging::LogLevel::Warn,
            "https_http_error",
            vec![
                ("model", request_model.clone()),
                ("status", status.as_u16().to_string()),
                (
                    "retry_after_secs",
                    retry_after
                        .map(|hint| hint.remaining().as_secs().to_string())
                        .unwrap_or_else(|| "none".to_string()),
                ),
                (
                    "body",
                    if tenant {
                        "<tenant upstream error body omitted>".to_owned()
                    } else {
                        body.clone()
                    },
                ),
                (
                    "elapsed_ms",
                    stream_started_at.elapsed().as_millis().to_string(),
                ),
            ],
        );

        // Never infer replay permission from an SSE error or an outer hosted
        // error string. This request was rejected before the stream started.
        if status == StatusCode::BAD_REQUEST
            && let Some(fallback) = round.persistent_fallback
            && let Some(reason) = fallback.rejection(&body)
        {
            round.persistent_rejection = Some(reason);
            return Ok(());
        }

        if !tenant
            && let Some(reason) = classify_unavailable_model_error(status, &body)
            && let Some(model_name) = request.get("model").and_then(|m| m.as_str())
        {
            jcode_base::provider::record_model_unavailable_for_scope(
                &catalog_scope,
                model_name,
                &reason,
            );
            jcode_base::logging::warn(&format!(
                "Recorded OpenAI model '{}' as unavailable: {}",
                model_name, reason
            ));
        }

        // Check if we need to refresh token
        if !tenant && should_refresh_token(status, &body) {
            if tx.is_closed() {
                return Ok(());
            }
            // The server rejected our access token (401/403). Proactively
            // refresh it in place so the retry loop reconnects with a fresh
            // token instead of surfacing a raw "Token refresh needed" error.
            let refresh_token = {
                let creds = credentials.read().await;
                creds.refresh_token.clone()
            };

            if refresh_token.is_empty() {
                return Err(OpenAIStreamFailure::Other(anyhow::anyhow!(
                    "OpenAI rejected the access token and no refresh token is available; run /login to re-authenticate: {}",
                    body
                )));
            }

            match force_refresh_openai_token(
                credential_mode,
                &credentials,
                &refresh_token,
                account_label.clone(),
            )
            .await
            {
                Ok(_) => {
                    jcode_base::logging::info(
                        "OpenAI access token rejected; refreshed credentials and will retry",
                    );
                    // Surface a retryable error so the retry loop reconnects
                    // with the freshly refreshed token.
                    return Err(OpenAIStreamFailure::Other(anyhow::anyhow!(
                        "openai token refreshed, retrying: {}",
                        body
                    )));
                }
                Err(refresh_err) => {
                    return Err(OpenAIStreamFailure::Other(anyhow::anyhow!(
                        "OpenAI token refresh failed; run /login to re-authenticate: {refresh_err:#}"
                    )));
                }
            }
        }

        // For rate limits, format structured payloads into a readable message.
        let msg = if status == StatusCode::TOO_MANY_REQUESTS {
            let detail = format_rate_limit_error(&body, retry_after.map(|hint| hint.remaining()));
            // Formatting a structured response can discard the only evidence
            // of plan exhaustion (the error code, not the human message).
            if jcode_provider_core::is_definitive_usage_exhaustion(&body)
                && !jcode_provider_core::is_definitive_usage_exhaustion(&detail)
            {
                format!("Usage exhausted: {detail}")
            } else {
                detail
            }
        } else {
            format!("OpenAI API error {}: {}", status, body)
        };
        let reset = if status == StatusCode::TOO_MANY_REQUESTS && is_chatgpt_mode {
            openai_rate_limit_format::quota_reset_unix_ms(
                &body,
                &request_model,
                chrono::Utc::now().timestamp_millis() as u64,
            )
        } else {
            None
        };
        if !tenant && let (Some(reset), Some(label)) = (reset, account_label) {
            // Make the denial visible to the very next session. Disk locking
            // and the atomic write belong on the blocking pool.
            let record = tokio::task::spawn_blocking(move || {
                match jcode_base::auth::account_pins::resolve_openai(&label) {
                    Ok(label) => jcode_base::usage::record_openai_quota_denial(
                        &label,
                        reset,
                        stream_started_at,
                    ),
                    Err(error) => jcode_base::logging::warn(&format!(
                        "Skipping quota update for unavailable account: {error}"
                    )),
                }
            });
            if record.await.is_err() {
                // A failed cache update must not supersede the provider's error or timing.
                jcode_base::logging::warn("OpenAI quota denial recording task did not finish");
            }
        }
        let error =
            jcode_provider_core::retry_after::error_with_provider_timing(msg, retry_after, reset);
        if tenant
            && is_chatgpt_mode
            && matches!(status.as_u16(), 400 | 404 | 422)
            && crate::tenant::is_chatgpt_plan_model_rejection(&body)
        {
            return Err(OpenAIStreamFailure::TenantPlanRejected(error));
        }
        return Err(OpenAIStreamFailure::Other(error));
    }

    // A tenant plan retry can accept a different model and then stream text
    // without an SSE model field. Report the accepted wire model, never a
    // rejected attempt, before the gateway commits the first output frame.
    if tenant
        && is_chatgpt_mode
        && tx
            .send(Ok(StreamEvent::ResolvedModel {
                model: request_model.clone(),
            }))
            .await
            .is_err()
    {
        return Ok(());
    }
    emit_connection_phase(&tx, ConnectionPhase::WaitingForResponse).await;

    if tx
        .send(Ok(StreamEvent::ConnectionType {
            connection: "https/sse".to_string(),
        }))
        .await
        .is_err()
    {
        return Ok(());
    }

    // Stream the response
    let mut draft_only = round.allow_draft_eof
        && !response
            .headers()
            .contains_key(reqwest::header::RETRY_AFTER);
    let mut saw_draft = false;
    let mut stream = OpenAIResponsesStream::new(response.bytes_stream())
        .with_persistent_reasoning(persistent_reasoning::enabled(request));
    if round.video.is_some() {
        stream.capture_output();
    }
    let mut saw_message_end = false;
    let mut progress = StreamProgress::new();

    // Idle timeout between nonempty transport chunks, including SSE comments
    // and status frames that do not yield agent events. Without this, a silently dead
    // connection (or a provider that never emits) would hang forever; with a
    // hardcoded short value, slow reasoning models that think silently for
    // minutes get cancelled prematurely. Resolved from
    // `[provider] stream_idle_timeout_secs` / `JCODE_STREAM_IDLE_TIMEOUT_SECS`
    // (issue #434).
    use futures::StreamExt;
    loop {
        let remaining_idle = idle_timeout.saturating_sub(stream.transport_idle_for());
        let Some(next) =
            while_consumer_open(&tx, tokio::time::timeout(remaining_idle, stream.next())).await
        else {
            return Ok(());
        };
        let result = match next {
            Ok(Some(result)) => result,
            Ok(None) => break, // stream ended normally
            Err(_) => {
                // next() may consume comments or unhandled status events without
                // yielding. They still prove the transport is alive. Do not
                // cancel a live response just because it has no visible output.
                if stream.transport_idle_for() < idle_timeout {
                    continue;
                }
                let mut fields = vec![
                    ("transport_bytes", stream.transport_bytes().to_string()),
                    (
                        "transport_idle_ms",
                        stream.transport_idle_for().as_millis().to_string(),
                    ),
                    ("model", request_model.clone()),
                    ("idle_timeout_secs", idle_timeout.as_secs().to_string()),
                    (
                        "elapsed_ms",
                        stream_started_at.elapsed().as_millis().to_string(),
                    ),
                ];
                fields.extend(progress.fields());
                fields.extend(response_ids.iter().cloned());
                log_openai_stream_lifecycle(
                    jcode_base::logging::LogLevel::Warn,
                    "https_stream_idle_timeout",
                    fields,
                );
                return Err(OpenAIStreamFailure::Other(anyhow::anyhow!(
                    "Stream read timeout: no data received for {} seconds",
                    idle_timeout.as_secs()
                )));
            }
        };
        match result {
            Ok(mut event) => {
                bind_requested_service_tier(&mut event, &requested_tier);
                if matches!(event, StreamEvent::MessageEnd { .. }) {
                    saw_message_end = true;
                }
                if let StreamEvent::Error {
                    message,
                    retry_after_secs,
                } = &event
                {
                    // An error frame ends the response. Do not wait for EOF
                    // or turn a terminal failure into a second timeout error.
                    if jcode_provider_core::recovery::turn_stop(message).is_some() {
                        return Err(OpenAIStreamFailure::Other(anyhow::Error::msg(
                            message.clone(),
                        )));
                    }
                    if !tenant
                        && let Some(model_name) = request.get("model").and_then(|m| m.as_str())
                    {
                        maybe_record_runtime_model_unavailable_from_stream_error(
                            &catalog_scope,
                            model_name,
                            message,
                        );
                    }
                    if is_retryable_error(&message.to_lowercase()) {
                        use jcode_provider_core::retry_after::{
                            RetryAfter, error_with_retry_after,
                        };
                        let mut fields = progress.fields();
                        fields.extend([
                            ("model", request_model.clone()),
                            (
                                "error",
                                if tenant {
                                    "<tenant upstream error omitted>".to_owned()
                                } else {
                                    message.clone()
                                },
                            ),
                            (
                                "elapsed_ms",
                                stream_started_at.elapsed().as_millis().to_string(),
                            ),
                        ]);
                        log_openai_stream_lifecycle(
                            jcode_base::logging::LogLevel::Warn,
                            "https_stream_retryable_error",
                            fields,
                        );
                        // The retry owner needs the same bounded hint as for HTTP failures.
                        return Err(OpenAIStreamFailure::Other(error_with_retry_after(
                            format!("Stream error: {message}"),
                            retry_after_secs
                                .map(Duration::from_secs)
                                .map(RetryAfter::from_duration),
                        )));
                    }
                    drop(tx.send(Ok(event)).await);
                    return Ok(());
                }
                // Fail closed on every tool (including a draft or a read-only
                // action), compaction, and any future unrecognized event.
                if draft_only {
                    match &event {
                        StreamEvent::TextDelta(text) | StreamEvent::ThinkingDelta(text) => {
                            saw_draft |= !text.is_empty();
                        }
                        StreamEvent::TextDone
                        | StreamEvent::ThinkingStart
                        | StreamEvent::ThinkingEnd
                        | StreamEvent::ThinkingDone { .. }
                        | StreamEvent::OpenAIReasoning { .. }
                        | StreamEvent::ResolvedModel { .. }
                        | StreamEvent::ServiceTier { .. }
                        | StreamEvent::TokenUsage { .. } => {}
                        _ => draft_only = false,
                    }
                }
                progress.record_event(&event);
                if let Some(recorder) = &mut usage_recorder {
                    recorder.observe_and_send(&event, &tx).await;
                }
                if let Some(exchange) = round.video.as_deref_mut() {
                    exchange.observe(&mut event);
                    if saw_message_end && exchange.needs_read(stream.take_completed_output()) {
                        // Internal continuation, not the end of the agent's turn.
                        break;
                    }
                }
                // Remember the actual negotiation before the consumer can
                // observe MessageEnd and start the next tool round. An SSE
                // error, EOF, abandoned request or video read is not success.
                if saw_message_end
                    && !tx.is_closed()
                    && let Some(http) = round.tenant
                    && (round.repaired_persistent || http.plan_model.is_some())
                {
                    let mut accepted = http.fallbacks.write().unwrap_or_else(|p| p.into_inner());
                    accepted.persistent_at_max |= round.repaired_persistent;
                    if let Some(model) = http.plan_model {
                        accepted.plan_model = Some(model);
                    }
                }
                if tx.send(Ok(event)).await.is_err() {
                    // Receiver dropped, stop streaming
                    log_openai_stream_lifecycle(
                        jcode_base::logging::LogLevel::Warn,
                        "consumer_dropped",
                        vec![
                            ("model", request_model.clone()),
                            ("transport", "https".to_string()),
                            (
                                "elapsed_ms",
                                stream_started_at.elapsed().as_millis().to_string(),
                            ),
                        ],
                    );
                    return Ok(());
                }
                // Completion is authoritative, even when the HTTP connection
                // remains open. Waiting for EOF can turn success into a timeout.
                if saw_message_end {
                    break;
                }
            }
            Err(e) => {
                let mut fields = vec![
                    ("model", request_model.clone()),
                    (
                        "error",
                        if tenant {
                            "<tenant upstream error omitted>".to_owned()
                        } else {
                            format!("{e:#}")
                        },
                    ),
                    (
                        "elapsed_ms",
                        stream_started_at.elapsed().as_millis().to_string(),
                    ),
                ];
                fields.extend(progress.fields());
                fields.extend(response_ids.iter().cloned());
                log_openai_stream_lifecycle(
                    jcode_base::logging::LogLevel::Warn,
                    "https_stream_error",
                    fields,
                );
                // The SSE parser already attaches "Stream error". Keep its typed
                // cause for transport classification, retries and tenant redaction.
                return Err(OpenAIStreamFailure::Other(e));
            }
        }
    }

    if !saw_message_end {
        log_openai_stream_lifecycle(
            jcode_base::logging::LogLevel::Warn,
            "https_eof_before_message_end",
            vec![
                ("model", request_model.clone()),
                (
                    "elapsed_ms",
                    stream_started_at.elapsed().as_millis().to_string(),
                ),
            ],
        );
        use jcode_provider_core::transport::TenantOpenAIHttpsEof;
        return Err(OpenAIStreamFailure::Other(if draft_only && saw_draft {
            TenantOpenAIHttpsEof.into()
        } else {
            anyhow::Error::msg(TenantOpenAIHttpsEof.to_string())
        }));
    }

    log_openai_stream_lifecycle(
        jcode_base::logging::LogLevel::Info,
        "https_stream_complete",
        vec![
            ("model", request_model),
            (
                "elapsed_ms",
                stream_started_at.elapsed().as_millis().to_string(),
            ),
        ],
    );
    Ok(())
}
