use super::*;
use jcode_provider_core::request_compression::CompressionMode;

pub(super) async fn force_refresh_oauth_token(
    credentials: Arc<RwLock<Option<CachedCredentials>>>,
    account_label: &Option<String>,
) -> Result<String> {
    force_refresh_oauth_token_with_refresh(credentials, account_label, |token, source| async move {
        oauth::refresh_claude_tokens_from_source(&token, &source).await
    })
    .await
}

pub(super) async fn force_refresh_oauth_token_with_refresh<F, Fut>(
    credentials: Arc<RwLock<Option<CachedCredentials>>>,
    account_label: &Option<String>,
    refresh: F,
) -> Result<String>
where
    F: FnOnce(String, auth::claude::ClaudeRefreshSource) -> Fut,
    Fut: std::future::Future<Output = Result<oauth::OAuthTokens>>,
{
    let cached = credentials.read().await.clone();
    let (refresh_token, refresh_source) = if let Some(cached) = cached {
        (cached.refresh_token, cached.refresh_source)
    } else {
        let (loaded, source) = match account_label.as_deref() {
            Some(label) => (
                auth::claude::load_credentials_for_account(label)?,
                auth::claude::ClaudeRefreshSource::Account(label.to_string()),
            ),
            None => auth::claude::load_credentials_with_source()?,
        };
        (loaded.refresh_token, source)
    };
    if refresh_token.is_empty() {
        anyhow::bail!("No refresh token available in Claude credentials");
    }
    let refreshed = refresh(refresh_token, refresh_source.clone())
        .await
        .context("OAuth refresh endpoint rejected the refresh token")?;
    *credentials.write().await = Some(CachedCredentials {
        access_token: refreshed.access_token.clone(),
        refresh_token: refreshed.refresh_token,
        expires_at: refreshed.expires_at,
        refresh_source,
    });
    Ok(refreshed.access_token)
}

#[derive(Debug)]
pub(super) struct AnthropicSendFailure;

impl std::fmt::Display for AnthropicSendFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Failed to send request to Anthropic API")
    }
}

fn needs_http1_retry(error: &anyhow::Error) -> bool {
    error.is::<AnthropicSendFailure>()
        && format!("{error:#}").contains("http2 error: keep-alive timed out")
}

// A stalled upload is better evidence for this request than the shared uplink
// estimate. Always still enforces the endpoint and minimum-size checks.
fn attempt_compression(mode: CompressionMode, retry_http1: bool) -> CompressionMode {
    match (mode, retry_http1) {
        (CompressionMode::Auto, true) => CompressionMode::Always,
        _ => mode,
    }
}

/// Repair only a rejected HTTP request. Each repair removes an unsupported
/// field or replay block, or uses the single allowed replacement model. Never
/// put an upstream error body in a status message or the host's logs.
fn repair_tenant_request(
    error: &anyhow::Error,
    request: &mut ApiRequest,
    model: &mut String,
    is_oauth: bool,
    allow_model_fallback: bool,
    settings: &reasoning_request::RetrySettings,
) -> Option<String> {
    let message = error.to_string().to_ascii_lowercase();
    let status = jcode_provider_core::transport::native_http_status(&message)?;
    if is_oauth_auth_error(&message) || (status != 429 && is_account_limit_error(&message)) {
        return None;
    }
    if status == 400 {
        if is_reasoning_unsupported_error(&message)
            && reasoning_request::recover_rejected_reasoning(request, model, is_oauth)
        {
            return Some(
                "Anthropic rejected optional reasoning fields, retrying without them".into(),
            );
        }
        if jcode_provider_anthropic::is_invalid_native_replay_error(&message)
            && jcode_provider_anthropic::downgrade_native_replay(&mut request.messages)
        {
            return Some("Anthropic rejected search history, retrying with text summaries".into());
        }
    }
    if !allow_model_fallback {
        return None;
    }
    let fallback = tenant_model_replacement(model, status, &message, is_oauth)?;
    settings.reshape(request, &fallback, is_oauth);
    *model = fallback;
    Some(format!(
        "Anthropic default model unavailable, trying {model}"
    ))
}

#[expect(
    clippy::too_many_arguments,
    reason = "stream retry helper needs auth/session/runtime knobs together and is kept local for clarity"
)]
pub(super) async fn run_stream_with_retries(
    client: Client,
    initial_token: String,
    is_oauth: bool,
    mut request: ApiRequest,
    tx: mpsc::Sender<Result<StreamEvent>>,
    credentials: Arc<RwLock<Option<CachedCredentials>>>,
    oauth_account_label: Option<String>,
    model_name: String,
    oauth_session_id: String,
    model_state: Arc<std::sync::RwLock<String>>,
    direct_transport: DirectTransportConfig,
    retry_settings: reasoning_request::RetrySettings,
) {
    let usage_label = if direct_transport.tenant {
        None
    } else {
        usage_recording::credential_label(is_oauth, &initial_token)
    };
    let mut token = initial_token;
    let mut last_error = None;
    let mut next_retry_delay = None;
    let mut attempted_forced_refresh = false;
    let original_model = model_name.clone();
    let mut model_name = model_name;
    // Track every model id we have already attempted so a retired/renamed
    // model only falls back to genuinely new candidates.
    let mut tried_models: Vec<String> = vec![original_model.clone()];
    // Transport faults get a longer budget than other transient errors; the
    // displayed maximum grows only once one has actually been seen.
    let mut retry_max = MAX_RETRIES;
    let mut first_failure_at: Option<std::time::Instant> = None;

    let mut retry_http1 = false;
    for attempt in 0..TRANSPORT_MAX_RETRIES {
        if tx.is_closed() {
            return;
        }
        if attempt > 0 && !direct_transport.tenant {
            // Exponential backoff with jitter: ~1s, ~2s, ~4s
            let delay = jcode_provider_core::retry_after::retry_delay(
                attempt,
                RETRY_BASE_DELAY_MS,
                next_retry_delay.take(),
            );
            let _ = tx
                .send(Ok(StreamEvent::ConnectionPhase {
                    phase: jcode_message_types::ConnectionPhase::Retrying {
                        attempt: attempt + 1,
                        max: retry_max,
                    },
                }))
                .await;
            if !jcode_provider_core::attempt_tracker::wait_to_retry(&tx, delay).await {
                return;
            }
            jcode_base::logging::info(&format!(
                "Retrying Anthropic API request (attempt {}/{})",
                attempt + 1,
                retry_max
            ));
        }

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
        let attempt_client = if attempt == 0 || direct_transport.tenant {
            client.clone()
        } else if retry_http1 {
            match jcode_provider_core::fresh_http1_transport_client() {
                Ok(client) => client,
                Err(error) => {
                    if let Err(error) = tx
                        .send(Err(anyhow::Error::new(error)
                            .context("Building Anthropic HTTP/1.1 retry client")))
                        .await
                    {
                        jcode_base::logging::debug(&format!(
                            "Could not report Anthropic HTTP/1.1 retry client error: {error}"
                        ));
                    }
                    return;
                }
            }
        } else {
            jcode_provider_core::fresh_transport_client()
        };

        let mut response_accepted = false;
        let response = stream_response(
            attempt_client,
            token.clone(),
            is_oauth,
            &request,
            attempt_tx,
            &model_name,
            &oauth_session_id,
            &direct_transport,
            attempt_compression(
                if direct_transport.tenant {
                    CompressionMode::Off
                } else {
                    jcode_base::provider::request_compression_mode()
                },
                retry_http1,
            ),
            &mut response_accepted,
            usage_label.as_deref(),
        );
        let Some(result) =
            jcode_provider_core::attempt_tracker::while_consumer_open(&tx, response).await
        else {
            return;
        };
        match result {
            Ok(()) => {
                if attempt_guard.finish_checked(&tx, None).await.is_none() {
                    return;
                }
                if direct_transport.tenant && model_name != original_model && !tx.is_closed() {
                    let mut current = model_state.write().unwrap_or_else(|p| p.into_inner());
                    if *current == original_model
                        && direct_transport
                            .tenant_model_fallback
                            .load(Ordering::Acquire)
                    {
                        *current = model_name;
                    }
                }
                return; // Success
            }
            Err(e) => {
                let Some(saw_output) = attempt_guard
                    .finish_checked(&tx, Some(&format!("{e:#}")))
                    .await
                else {
                    return;
                };
                // Tenant preflight owns all transport, auth and account retries.
                // Only request-shape corrections are local. Never replay an
                // accepted request, even if the stream has not yet emitted text.
                if direct_transport.tenant {
                    let allow_model_fallback = model_name == original_model
                        && direct_transport
                            .tenant_model_fallback
                            .load(Ordering::Acquire);
                    if !response_accepted
                        && !saw_output
                        && attempt + 1 < TRANSPORT_MAX_RETRIES
                        && let Some(detail) = repair_tenant_request(
                            &e,
                            &mut request,
                            &mut model_name,
                            is_oauth,
                            allow_model_fallback,
                            &retry_settings,
                        )
                    {
                        if tx
                            .send(Ok(StreamEvent::StatusDetail { detail }))
                            .await
                            .is_err()
                        {
                            return;
                        }
                        continue;
                    }
                    let _ = tx.send(Err(e)).await;
                    return;
                }
                // Use the full anyhow source chain ({:#}) rather than just the top
                // context. The underlying cause (e.g. the HTTP/2 "stream error" or
                // a connection reset) lives deeper than "Failed to send request to
                // Anthropic API", and the retry classifier needs to see it.
                let error_str = format!("{e:#}").to_lowercase();

                // The cloud router owns request-local account selection and
                // refresh. Never retry against or consult the host's saved pool
                // before exposing an initial tenant auth/quota failure.
                // OAuth auth failures: force refresh and retry once immediately.
                if !direct_transport.tenant
                    && is_oauth
                    && is_oauth_auth_error(&error_str)
                    && !attempted_forced_refresh
                {
                    attempted_forced_refresh = true;
                    jcode_base::logging::info(
                        "Anthropic OAuth authentication failed, forcing token refresh...",
                    );
                    if tx
                        .send(Ok(StreamEvent::ConnectionPhase {
                            phase: jcode_message_types::ConnectionPhase::Authenticating,
                        }))
                        .await
                        .is_err()
                    {
                        return;
                    }
                    match force_refresh_oauth_token(Arc::clone(&credentials), &oauth_account_label)
                        .await
                    {
                        Ok(refreshed_token) => {
                            jcode_base::logging::info(
                                "Forced OAuth token refresh succeeded, retrying request.",
                            );
                            token = refreshed_token;
                            last_error = Some(e);
                            continue;
                        }
                        Err(refresh_err) => {
                            let _ = tx
                                .send(Err(anyhow::anyhow!(
                                    "{}\n\nAutomatic Claude OAuth refresh failed: {}\nRun `jcode login --provider claude` (preferred) or `claude`, then retry.",
                                    e,
                                    refresh_err
                                )))
                                .await;
                            return;
                        }
                    }
                }

                // Resolve the local catalog only on model recovery, never on the
                // tenant path or from a union of other credentials' model IDs.
                let recovery_scope =
                    || catalog::local_scope_for_route(is_oauth, oauth_account_label.as_deref());

                // Model not found (e.g. a retired or renamed model id): the
                // server rejects the request up front with a 404 before any
                // output streams. Transparently fall back to the *best* available
                // model so the in-flight request still completes instead of
                // hard-failing, and persist the switch so later turns reuse the
                // working model. The fallback honors any server "Please use X"
                // recommendation, then the shared flagship-first quality order,
                // and never downgrades to a cheaper tier when a stronger model is
                // available (see `anthropic_fallback_model`).
                if !direct_transport.tenant
                    && is_model_not_found_error(&error_str)
                    && !saw_output
                    && let Some(fallback) =
                        anthropic_fallback_model(&tried_models, &error_str, &recovery_scope())
                {
                    jcode_base::logging::warn(&format!(
                        "Anthropic model '{}' is not available ({}); retrying with fallback '{}'",
                        model_name, e, fallback
                    ));
                    // Surface the substitution so the user is not silently moved
                    // to a different model than they selected.
                    let _ = tx
                        .send(Ok(StreamEvent::StatusDetail {
                            detail: format!(
                                "⚠ '{}' is unavailable; falling back to '{}'",
                                strip_1m_suffix(&model_name),
                                strip_1m_suffix(&fallback)
                            ),
                        }))
                        .await;
                    retry_settings.reshape(&mut request, &fallback, is_oauth);
                    *model_state
                        .write()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()) = fallback.clone();
                    tried_models.push(fallback.clone());
                    model_name = fallback;
                    last_error = Some(e);
                    continue;
                }

                // Anthropic OAuth can reject Fable with a model-scoped weekly
                // quota error before the usage cache observes the exhausted
                // window. This is terminal for Fable, not a transient 429.
                if !direct_transport.tenant
                    && is_oauth
                    && !saw_output
                    && is_fable_scoped_limit_error(&model_name, &error_str)
                    && let Some(fallback) =
                        AnthropicProvider::best_available_opus_model(&model_name, &recovery_scope())
                {
                    jcode_base::logging::warn(&format!(
                        "Anthropic Fable weekly quota is exhausted ({}); retrying with '{}'",
                        e, fallback
                    ));
                    let _ = tx
                        .send(Ok(StreamEvent::StatusDetail {
                            detail: format!(
                                "⚠ '{}' weekly limit reached; switching to '{}'",
                                strip_1m_suffix(&model_name),
                                strip_1m_suffix(&fallback)
                            ),
                        }))
                        .await;
                    retry_settings.reshape(&mut request, &fallback, is_oauth);
                    *model_state
                        .write()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()) = fallback.clone();
                    tried_models.push(fallback.clone());
                    model_name = fallback;
                    last_error = Some(e);
                    continue;
                }

                // Reasoning request rejected (e.g. a model listed with effort or
                // thinking capabilities that the live API does not actually
                // accept: "adaptive thinking is not supported on this model" or
                // "This model does not support the effort parameter."). Self-heal
                // once by stripping optional reasoning fields. Always-on models
                // only drop effort, preserving summarized adaptive thinking and
                // binding controls. If those fields are rejected too, surface
                // the error rather than silently changing conversation semantics.
                if (request.thinking.is_some() || request.output_config.is_some())
                    && !saw_output
                    && is_reasoning_unsupported_error(&error_str)
                    && reasoning_request::recover_rejected_reasoning(
                        &mut request,
                        &model_name,
                        is_oauth,
                    )
                {
                    jcode_base::logging::warn(&format!(
                        "Anthropic model '{}' rejected the reasoning request ({}); retrying with compatible reasoning fields",
                        model_name, e
                    ));
                    last_error = Some(e);
                    continue;
                }

                // Definitive exhaustion cannot recover by sleeping. Model-scoped
                // recovery above still gets first refusal, including earned resets.
                if is_oauth
                    && !saw_output
                    && is_account_limit_error(&error_str)
                    && oauth_account_label.as_deref().is_some_and(|label| {
                        jcode_base::usage::account_known_exhausted(
                            jcode_base::usage::MultiAccountProviderKind::Anthropic,
                            label,
                        )
                    })
                {
                    // The API often uses the same generic 429 for exhausted plan
                    // usage and burst throttles. Preserve verified account usage
                    // evidence so the outer router can skip its countdown too.
                    if tx
                        .send(Err(anyhow::anyhow!("Usage exhausted: {e:#}")))
                        .await
                        .is_err()
                    {
                        jcode_base::logging::debug("Anthropic exhaustion event receiver closed");
                    }
                    return;
                }
                if !saw_output
                    && jcode_provider_core::failover::is_definitive_usage_exhaustion(&error_str)
                {
                    if tx.send(Err(e)).await.is_err() {
                        jcode_base::logging::debug("Anthropic exhaustion event receiver closed");
                    }
                    return;
                }

                let retry_recoverable_limit =
                    error_classification::should_retry_recoverable_rate_limit(
                        &error_str,
                        jcode_provider_core::retry_after::retry_after_from_error(&e),
                        jcode_base::config::Config::load()
                            .provider
                            .anthropic_retry_recoverable_rate_limits,
                    );

                // Account routing owns pre-output OAuth quota/auth failures when
                // other pool members exist, even if they are cooling down. Let
                // the router decide whether to rotate or report exhaustion.
                // Waiting through this runtime's Retry-After backoff would hide
                // the error for up to two minutes. Preserve refresh/model recovery
                // above and retain transport and post-output retries below.
                // WaitingForResponse commits routing to this runtime after HTTP
                // success, so early SSE errors still belong to its inner retry.
                if is_oauth
                    && !saw_output
                    && !response_accepted
                    && (is_account_limit_error(&error_str) || is_oauth_auth_error(&error_str))
                    && jcode_base::provider::has_alternate_account_in_pool("claude")
                    && !retry_recoverable_limit
                {
                    let _ = tx.send(Err(e)).await;
                    return;
                }

                // Replayed web search payloads are bound to the account that
                // produced them. After a fork or account switch Anthropic
                // rejects them, so resend with plain-text summaries instead of
                // bricking the session.
                if !saw_output
                    && jcode_provider_anthropic::is_invalid_native_replay_error(&error_str)
                    && jcode_provider_anthropic::downgrade_native_replay(&mut request.messages)
                {
                    jcode_base::logging::warn(&format!(
                        "Anthropic rejected replayed server tool blocks; retrying with text summaries: {}",
                        e
                    ));
                    last_error = Some(e);
                    continue;
                }

                // Check if this is a transient/retryable error
                let since_first_failure = first_failure_at
                    .get_or_insert_with(std::time::Instant::now)
                    .elapsed();
                let is_transport_fault =
                    jcode_provider_core::is_transient_transport_error(&error_str);
                if should_retry_transient(&error_str, attempt, since_first_failure) {
                    if !retry_http1 && needs_http1_retry(&e) {
                        retry_http1 = true;
                        jcode_base::logging::info(
                            "Anthropic HTTP/2 keepalive timed out before headers, retrying this request over HTTP/1.1",
                        );
                    }
                    if is_transport_fault {
                        retry_max = TRANSPORT_MAX_RETRIES;
                    }
                    if saw_output {
                        // The fault hit mid-stream after partial output reached
                        // the consumer. Tell it to discard the partial attempt
                        // so the retried response replays cleanly instead of
                        // duplicating.
                        jcode_base::logging::warn(&format!(
                            "Transient error after partial output; rolling back partial attempt and retrying: {}",
                            e
                        ));
                        if tx
                            .send(Ok(StreamEvent::RetryRollback {
                                attempt: attempt + 2,
                                max: retry_max,
                            }))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    } else {
                        jcode_base::logging::info(&format!("Transient error, will retry: {}", e));
                    }
                    next_retry_delay = jcode_provider_core::retry_after::retry_after_from_error(&e);
                    last_error = Some(e);
                    continue;
                }

                // Non-retryable or final attempt
                if !direct_transport.tenant && is_oauth && is_oauth_auth_error(&error_str) {
                    let _ = tx
                        .send(Err(anyhow::anyhow!(
                            "{}\n\nClaude OAuth authentication failed. Run `jcode login --provider claude` (preferred) or `claude`, then retry.",
                            e
                        )))
                        .await;
                } else if is_transport_fault && attempt > 0 {
                    // Say that retries already happened and why they failed,
                    // so the raw transport error is not mistaken for a
                    // provider or model problem.
                    let _ = tx
                        .send(Err(e.context(format!(
                            "Network unstable: {} attempts over {}s all failed at the transport level",
                            attempt + 1,
                            since_first_failure.as_secs().max(1)
                        ))))
                        .await;
                } else {
                    let _ = tx.send(Err(e)).await;
                }
                return;
            }
        }
    }

    // All retries exhausted
    if let Some(e) = last_error {
        let _ = tx
            .send(Err(anyhow::anyhow!(
                "Failed after {} retries: {}",
                TRANSPORT_MAX_RETRIES,
                e
            )))
            .await;
    }
}

#[cfg(test)]
mod transport_retry_tests {
    use super::*;

    #[test]
    fn http1_fallback_promotes_only_automatic_compression() {
        use CompressionMode::*;
        for (configured, normal, fallback) in [
            (Off, Off, Off),
            (Auto, Auto, Always),
            (Always, Always, Always),
        ] {
            assert_eq!(attempt_compression(configured, false), normal);
            assert_eq!(attempt_compression(configured, true), fallback);
        }
    }

    #[test]
    fn http1_retry_requires_pre_header_send_and_h2_keepalive_timeout() {
        let h2_fault =
            "client error (SendRequest): http2 error: keep-alive timed out: operation timed out";
        assert!(needs_http1_retry(
            &anyhow::anyhow!(h2_fault).context(AnthropicSendFailure)
        ));
        // A body read or server-supplied error with identical text is not a send failure.
        assert!(!needs_http1_retry(&anyhow::anyhow!(h2_fault)));
        for other in [
            "connection reset",
            "http2 error: GOAWAY",
            "Initial response timeout",
            "keep-alive timed out",
        ] {
            assert!(!needs_http1_retry(
                &anyhow::anyhow!(other).context(AnthropicSendFailure)
            ));
        }
    }
}
