use super::openai_stream_cancellation::while_consumer_open;
use super::openai_stream_runtime::{
    note_socket_reset, recover_opaque_ws_rejection, stream_response_explicit,
    stream_response_websocket_persistent, try_persistent_ws_continuation,
};
use super::response_request::canonical_request_fields;
use super::*;
use jcode_message_types::cache::{CacheObservation, WebSocketReset};

#[path = "openai_catalog_prefetch.rs"]
mod catalog_prefetch;

#[cfg(test)]
#[path = "openai_canonical_logging_tests.rs"]
mod canonical_logging_tests;

/// Whether a model catalog fetch error is an auth rejection (401/403) that a
/// token force-refresh may fix, as opposed to a network/server failure.
fn catalog_error_is_auth_rejection(err: &anyhow::Error) -> bool {
    err.downcast_ref::<jcode_base::provider::ModelCatalogHttpStatus>()
        .is_some_and(|status| status.0 == 401 || status.0 == 403)
}

#[async_trait]
impl Provider for OpenAIProvider {
    fn set_session_id(&self, session_id: &str) {
        if session_id.is_empty() {
            return;
        }
        let mut current = self
            .cache_session_id
            .write()
            .unwrap_or_else(|p| p.into_inner());
        if *current != session_id {
            *current = session_id.to_owned();
            drop(current);
            self.auto_compaction_suspended
                .store(false, AtomicOrdering::Relaxed);
            self.prewarm.clear();
            self.clear_persistent_ws_try("OpenAI session changed");
        }
    }

    fn set_oauth_account(&self, label: Option<&str>) -> Result<()> {
        self.bind_account_pin(
            label
                .map(jcode_base::auth::account_pins::openai_pin)
                .transpose()?,
        )
    }

    fn oauth_account_pin(&self) -> Option<jcode_provider_core::AccountPin> {
        self.oauth_account_scope().pin().cloned()
    }

    fn oauth_account_scope(&self) -> jcode_provider_core::AccountScope {
        self.oauth_account
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn implicit_oauth_account_label(&self) -> Option<String> {
        self.serving_oauth_account_label()
    }

    fn oauth_account_label(&self) -> Option<String> {
        let pin = self.oauth_account_pin()?;
        Some(jcode_base::auth::account_pins::resolve_openai(&pin).unwrap_or(pin.label))
    }

    fn restore_account_pin(
        &self,
        kind: jcode_provider_core::AccountProviderKind,
        pin: &jcode_provider_core::AccountPin,
    ) -> Result<()> {
        anyhow::ensure!(
            kind == jcode_provider_core::AccountProviderKind::OpenAi,
            "Account provider is not configured"
        );
        self.restore_account_binding(pin)
    }

    fn set_oauth_account_pin(&self, pin: &jcode_provider_core::AccountPin) -> Result<()> {
        self.bind_account_pin(Some(pin.clone()))
    }

    fn serving_oauth_account_label(&self) -> Option<String> {
        if let Some(label) = self.oauth_account_label() {
            return Some(label);
        }
        let credentials = self.credentials.try_read().ok()?;
        if !Self::is_chatgpt_mode(&credentials) || self.is_browser_only() {
            return None;
        }
        if !self.cached_default_source_is_current(&credentials) {
            return None;
        }
        let accounts = jcode_base::auth::codex::list_accounts().ok()?;
        jcode_base::auth::codex::account_label_for_credentials(&accounts, &credentials)
    }

    fn active_oauth_account_email(&self) -> Option<String> {
        let credentials = match self.credentials.try_read() {
            Ok(credentials) => credentials,
            Err(error) => {
                jcode_base::logging::debug(&format!(
                    "OpenAI account identity deferred while credentials are in use: {error}"
                ));
                return None;
            }
        };
        if !Self::is_chatgpt_mode(&credentials) || self.is_browser_only() {
            return None;
        }
        if !self.cached_default_source_is_current(&credentials) {
            return None;
        }
        let accounts = match jcode_base::auth::codex::list_accounts() {
            Ok(accounts) => Some(accounts),
            Err(error) => {
                jcode_base::logging::warn(&format!(
                    "Cannot read OpenAI OAuth account identities: {error:#}"
                ));
                None
            }
        };
        accounts
            .and_then(|accounts| {
                accounts.into_iter().find_map(|account| {
                    let matches = (!credentials.access_token.is_empty()
                        && account.access_token == credentials.access_token)
                        || (!credentials.refresh_token.is_empty()
                            && account.refresh_token == credentials.refresh_token);
                    matches.then_some(account.email).flatten()
                })
            })
            .or_else(|| {
                credentials
                    .id_token
                    .as_deref()
                    .and_then(jcode_base::auth::codex::extract_email)
            })
    }

    fn reload_credentials(&self) {
        self.reload_credentials_now();
    }

    fn credential_mode(&self) -> jcode_provider_core::CredentialMode {
        self.credential_mode_snapshot()
    }

    fn set_credential_mode(&self, mode: jcode_provider_core::CredentialMode) -> anyhow::Result<()> {
        OpenAIProvider::set_credential_mode(self, mode)
    }

    async fn prewarm(&self, tools: &[ToolDefinition], system: &str) {
        self.prewarm_request(tools, system).await;
    }

    async fn complete(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolDefinition],
        system: &str,
        resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        self.sync_credentials().await?;
        self.finalize_catalog_default(messages, resume_session_id)
            .await;
        let selected_model = self.model();
        if is_chatgpt_web_model(&selected_model) {
            let messages = jcode_base::message::video::for_provider(messages, self)?;
            return Arc::clone(&self.chatgpt_web)
                .complete(&messages, tools, system, &selected_model)
                .await;
        }

        let (mut request, mut persistent_fallback) =
            self.response_request(messages, tools, system).await;
        let is_chatgpt_mode = Self::is_chatgpt_mode(&*self.credentials.read().await);
        let video = video::Turn::attach(&mut request, messages, is_chatgpt_mode, false)?;
        let input = request["input"]
            .as_array()
            .context("OpenAI request input is not an array")?;
        // The builder can prepend a developer item. The continuation cursor
        // must count the same wire items that are hashed for prefix checks.
        let input_item_count = input.len();
        let model_id = openai_request_model(&request);

        // --- Persistent WebSocket continuation path ---
        // Try to reuse an existing WebSocket connection with previous_response_id
        // to send only incremental input items instead of the full conversation.
        let persistent_ws = Arc::clone(&self.persistent_ws);
        let transport_mode_snapshot = if video.is_some() {
            // Native video uses stateless output replay. Never send unsampled
            // Codex references or partial continuations to a warmed socket.
            OpenAITransportMode::HTTPS
        } else {
            self.transport_mode
                .try_read()
                .map(|g| *g)
                .unwrap_or(OpenAITransportMode::HTTPS)
                .for_request(&request)
        };
        let use_websocket_transport = match transport_mode_snapshot {
            OpenAITransportMode::HTTPS => false,
            OpenAITransportMode::WebSocket => true,
            OpenAITransportMode::Auto => Self::should_prefer_websocket(&model_id),
        };
        if use_websocket_transport {
            // A later HTTPS fallback may follow a live WebSocket response.
            persistent_fallback = None;
            let warmed = self
                .prewarm
                .take_ready(&request, &*self.credentials.read().await);
            if let Some(state) = warmed {
                let mut guard = persistent_ws.lock().await;
                if guard.is_none() {
                    let connected_at = state.connected_at;
                    *guard = Some(state);
                    drop(guard);
                    spawn_persistent_ws_keepalive(
                        Arc::downgrade(&persistent_ws),
                        connected_at,
                        model_id.clone(),
                    );
                }
            }
        } else {
            self.prewarm.clear();
        }
        let empty_tools = serde_json::json!([]);
        let request_tools = request.get("tools").unwrap_or(&empty_tools);
        let request_instructions = request.get("instructions");
        let request_tool_count = request_tools
            .as_array()
            .map(|tools| tools.len())
            .unwrap_or(tools.len());
        let canonical_fields = canonical_request_fields(&request);
        let prompt_cache_key_hash = request
            .get("prompt_cache_key")
            .map(jcode_provider_core::fingerprint::stable_hash_json);
        let wire_input = jcode_provider_core::fingerprint::log_provider_canonical_input_fields(
            "openai",
            &model_id,
            "openai_responses_full",
            &canonical_fields,
            input,
            request_instructions,
            Some(request_tools),
            Some(request_tool_count),
            &[
                (
                    "transport_mode",
                    transport_mode_snapshot.as_str().to_string(),
                ),
                ("websocket_preferred", use_websocket_transport.to_string()),
                ("input_item_count", input_item_count.to_string()),
                ("chatgpt_mode", is_chatgpt_mode.to_string()),
                ("request_kind", "full".to_string()),
                ("cache_namespace", "full_request".to_string()),
                (
                    "prompt_cache_key_present",
                    request.get("prompt_cache_key").is_some().to_string(),
                ),
                (
                    "prompt_cache_key_hash",
                    format!("{:?}", prompt_cache_key_hash),
                ),
                (
                    "prompt_cache_retention",
                    request
                        .get("prompt_cache_retention")
                        .map(|value| value.to_string())
                        .unwrap_or_else(|| "null".to_string()),
                ),
                (
                    "service_tier",
                    request
                        .get("service_tier")
                        .map(|value| value.to_string())
                        .unwrap_or_else(|| "null".to_string()),
                ),
            ],
        );
        let usage_diag = match self.credentials.try_read() {
            Ok(credentials) => super::openai_stream_runtime::serving_account_diag(&credentials).0,
            Err(_) => "account=unknown (credentials busy)".to_string(),
        };
        log_openai_stream_lifecycle(
            jcode_base::logging::LogLevel::Info,
            "request_start",
            vec![
                ("model", model_id.clone()),
                (
                    "transport_mode",
                    transport_mode_snapshot.as_str().to_string(),
                ),
                ("websocket_preferred", use_websocket_transport.to_string()),
                ("input_item_count", input_item_count.to_string()),
                ("tool_count", request_tool_count.to_string()),
                ("chatgpt_mode", is_chatgpt_mode.to_string()),
                ("request_kind", "full".to_string()),
                (
                    "prompt_cache_key_present",
                    request.get("prompt_cache_key").is_some().to_string(),
                ),
                (
                    "prompt_cache_key_hash",
                    format!("{:?}", prompt_cache_key_hash),
                ),
                (
                    "prompt_cache_retention",
                    request
                        .get("prompt_cache_retention")
                        .map(|value| value.to_string())
                        .unwrap_or_else(|| "null".to_string()),
                ),
                (
                    "service_tier",
                    request
                        .get("service_tier")
                        .map(|value| value.to_string())
                        .unwrap_or_else(|| "null".to_string()),
                ),
            ],
        );
        jcode_base::logging::info(&format!(
            "OpenAI limit diag: request start model={} transport_mode={} websocket_preferred={} usage=({}) provider=({})",
            model_id,
            transport_mode_snapshot.as_str(),
            use_websocket_transport,
            usage_diag,
            self.diagnostic_state_summary()
        ));

        let (tx, rx) = mpsc::channel::<Result<StreamEvent>>(100);

        let credentials = Arc::clone(&self.credentials);
        let account_label = self.refresh_account_label();
        let credential_mode = self.credential_mode_snapshot();
        let transport_mode = transport_mode_snapshot;
        let websocket_cooldowns = Arc::clone(&self.websocket_cooldowns);
        let websocket_failure_streaks = Arc::clone(&self.websocket_failure_streaks);
        let model_for_transport = model_id.clone();
        let client = self.client.clone();
        let panic_tx = tx.clone();

        tokio::spawn(async move {
            let stream_task = async move {
                let Some(input) = request["input"].as_array() else {
                    if tx
                        .send(Err(anyhow::anyhow!("OpenAI request input is not an array")))
                        .await
                        .is_err()
                    {
                        jcode_base::logging::debug(
                            "OpenAI stream consumer closed before request validation error could be delivered",
                        );
                    }
                    return;
                };
                // Video turns rewrite input across sampling rounds. Do not use
                // the pre-sampling request as positive prefix evidence.
                if video.is_none()
                    && tx
                        .send(Ok(StreamEvent::CacheObservation(CacheObservation::Input(
                            wire_input,
                        ))))
                        .await
                        .is_err()
                {
                    return;
                }
                let mut retry_diagnostics =
                    super::openai_retry_diagnostics::OpenAIRetryDiagnostics::default();
                // Attempt persistent WebSocket continuation first
                if use_websocket_transport {
                    // Track output: a continuation that streams partial output
                    // and then fails falls through to a fresh-connection replay
                    // from the top, which must roll the partial output back.
                    let (attempt_tx, attempt_guard) =
                        jcode_provider_core::attempt_tracker::track_attempt_output(tx.clone());
                    let continuation_result = while_consumer_open(
                        &tx,
                        try_persistent_ws_continuation(
                            &persistent_ws,
                            &credentials,
                            &request,
                            input,
                            input_item_count,
                            &attempt_tx,
                        ),
                    )
                    .await;
                    let Some(continuation_result) = continuation_result else {
                        return;
                    };
                    drop(attempt_tx);
                    let failure = match &continuation_result {
                        PersistentWsResult::Failed(message) => Some(message.as_str()),
                        PersistentWsResult::OpaqueWsRejection => Some("WebSocket request rejected"),
                        PersistentWsResult::NotAvailable => {
                            Some("WebSocket continuation unavailable")
                        }
                        PersistentWsResult::Success | PersistentWsResult::TerminalError => None,
                    };
                    let Some(saw_output) = attempt_guard.finish_checked(&tx, failure).await else {
                        return;
                    };

                    match continuation_result {
                        PersistentWsResult::OpaqueWsRejection => {
                            note_socket_reset(&tx, WebSocketReset::ReuseFailed).await;
                            recover_opaque_ws_rejection(
                                credential_mode,
                                Arc::clone(&credentials),
                                account_label.clone(),
                                &request,
                                &tx,
                            )
                            .await;
                            return;
                        }
                        PersistentWsResult::TerminalError => return,
                        PersistentWsResult::Success => {
                            log_openai_stream_lifecycle(
                                jcode_base::logging::LogLevel::Info,
                                "persistent_reuse_success",
                                vec![
                                    ("model", model_for_transport.clone()),
                                    ("transport", "websocket".to_string()),
                                ],
                            );
                            record_websocket_success(
                                &websocket_cooldowns,
                                &websocket_failure_streaks,
                                &model_for_transport,
                            )
                            .await;
                            return;
                        }
                        PersistentWsResult::NotAvailable => {
                            log_openai_stream_lifecycle(
                                jcode_base::logging::LogLevel::Info,
                                "persistent_reuse_unavailable",
                                vec![
                                    ("model", model_for_transport.clone()),
                                    ("transport", "websocket".to_string()),
                                ],
                            );
                            jcode_base::logging::info(
                                "No persistent WS connection available; using fresh connection",
                            );
                        }
                        PersistentWsResult::Failed(err) => {
                            log_openai_stream_lifecycle(
                                jcode_base::logging::LogLevel::Warn,
                                "persistent_reuse_failed",
                                vec![
                                    ("model", model_for_transport.clone()),
                                    ("transport", "websocket".to_string()),
                                    ("error", err.clone()),
                                ],
                            );
                            jcode_base::logging::warn(&format!(
                                "Persistent WS continuation failed: {}; using fresh connection",
                                err
                            ));
                            if saw_output {
                                // The failed continuation already streamed
                                // partial output; the fresh connection below
                                // replays the response from the top, so roll
                                // the partial output back on the consumer.
                                let _ = tx
                                    .send(Ok(StreamEvent::RetryRollback {
                                        attempt: 1,
                                        max: MAX_RETRIES,
                                    }))
                                    .await;
                            }
                            note_socket_reset(&tx, WebSocketReset::ReuseFailed).await;
                            if let Some(notice) = retry_diagnostics.record(&err) {
                                emit_status_detail(&tx, notice).await;
                            }
                        }
                    }
                }

                // Normal path: fresh connection with full input (with retry logic)
                let mut last_error = None;
                let mut force_https_for_request = false;
                let mut skip_backoff_once = false;
                let mut next_retry_delay = None;

                for attempt in 0..MAX_RETRIES {
                    if tx.is_closed() {
                        return;
                    }
                    if attempt > 0 {
                        emit_connection_phase(
                            &tx,
                            jcode_message_types::ConnectionPhase::Retrying {
                                attempt: attempt + 1,
                                max: MAX_RETRIES,
                            },
                        )
                        .await;
                    }
                    if attempt > 0 && !skip_backoff_once {
                        let delay = jcode_provider_core::retry_after::retry_delay(
                            attempt,
                            RETRY_BASE_DELAY_MS,
                            next_retry_delay.take(),
                        );
                        if while_consumer_open(&tx, tokio::time::sleep(delay))
                            .await
                            .is_none()
                        {
                            return;
                        }
                        jcode_base::logging::info(&format!(
                            "Retrying OpenAI API request (attempt {}/{})",
                            attempt + 1,
                            MAX_RETRIES
                        ));
                    }
                    skip_backoff_once = false;

                    let transport = if force_https_for_request {
                        OpenAITransport::HTTPS
                    } else {
                        match transport_mode {
                            OpenAITransportMode::HTTPS => OpenAITransport::HTTPS,
                            OpenAITransportMode::WebSocket => OpenAITransport::WebSocket,
                            OpenAITransportMode::Auto => {
                                if !Self::should_prefer_websocket(&model_for_transport) {
                                    OpenAITransport::HTTPS
                                } else if let Some(remaining) = websocket_cooldown_remaining(
                                    &websocket_cooldowns,
                                    &model_for_transport,
                                )
                                .await
                                {
                                    jcode_base::logging::info(&format!(
                                        "OpenAI websocket cooldown active for model='{}' ({}s remaining); using HTTPS",
                                        model_for_transport,
                                        remaining.as_secs()
                                    ));
                                    emit_status_detail(
                                        &tx,
                                        format!(
                                            "https cooldown {}",
                                            format_status_duration(remaining)
                                        ),
                                    )
                                    .await;
                                    OpenAITransport::HTTPS
                                } else {
                                    OpenAITransport::WebSocket
                                }
                            }
                        }
                    };

                    let transport_label = transport.as_str();
                    let attempt_started = Instant::now();
                    log_openai_stream_lifecycle(
                        jcode_base::logging::LogLevel::Info,
                        "attempt_start",
                        vec![
                            ("model", model_for_transport.clone()),
                            ("attempt", (attempt + 1).to_string()),
                            ("max_attempts", MAX_RETRIES.to_string()),
                            ("transport", transport_label.to_string()),
                            ("transport_mode", transport_mode.as_str().to_string()),
                            ("forced_https", force_https_for_request.to_string()),
                        ],
                    );
                    jcode_base::logging::info(&format!(
                        "OpenAI stream attempt {}/{} using transport '{}'; model='{}'; mode='{}'",
                        attempt + 1,
                        MAX_RETRIES,
                        transport_label,
                        model_for_transport,
                        transport_mode.as_str()
                    ));

                    let use_websocket = matches!(transport, OpenAITransport::WebSocket);
                    // Track whether this attempt streams replay-visible output
                    // so a mid-stream transport fault can roll the partial
                    // output back on the consumer before the retry (or HTTPS
                    // fallback) replays the response from the top.
                    let (attempt_tx, attempt_guard) =
                        jcode_provider_core::attempt_tracker::track_attempt_output(tx.clone());
                    let result = if use_websocket {
                        stream_response_websocket_persistent(
                            credential_mode,
                            Arc::clone(&credentials),
                            account_label.clone(),
                            &request,
                            attempt_tx,
                            Arc::clone(&persistent_ws),
                            input_item_count,
                        )
                        .await
                    } else {
                        // Retries use a fresh unpooled client: the fault that
                        // broke attempt N (e.g. TLS BadRecordMac from a
                        // corrupting middlebox) may also have poisoned other
                        // idle pooled connections opened through the same
                        // path, so reusing the shared pool can fail
                        // identically. A fresh client guarantees a brand-new
                        // TCP+TLS connection. (Websocket attempts always dial
                        // a new connection already.)
                        let attempt_client = if attempt == 0 {
                            client.clone()
                        } else {
                            jcode_provider_core::fresh_transport_client()
                        };
                        stream_response_explicit(
                            credential_mode,
                            attempt_client,
                            Arc::clone(&credentials),
                            account_label.clone(),
                            &request,
                            if force_https_for_request {
                                let reason = last_error
                                    .as_ref()
                                    .map(|error: &anyhow::Error| {
                                        summarize_websocket_fallback_reason(&error.to_string())
                                    })
                                    .unwrap_or("websocket error");
                                format!("https fallback: {}", reason)
                            } else if let Some(remaining) = websocket_cooldown_remaining(
                                &websocket_cooldowns,
                                &model_for_transport,
                            )
                            .await
                            {
                                format!("https cooldown {}", format_status_duration(remaining))
                            } else {
                                "https".to_string()
                            },
                            attempt_tx,
                            None,
                            video.as_ref(),
                            persistent_fallback.take(),
                        )
                        .await
                    };
                    let failure = result.as_ref().err().map(OpenAIStreamFailure::detail);
                    let Some(saw_output) =
                        attempt_guard.finish_checked(&tx, failure.as_deref()).await
                    else {
                        return;
                    };

                    match result {
                        Err(OpenAIStreamFailure::OpaqueWsRejection) => {
                            recover_opaque_ws_rejection(
                                credential_mode,
                                Arc::clone(&credentials),
                                account_label.clone(),
                                &request,
                                &tx,
                            )
                            .await;
                            return;
                        }
                        Ok(()) => {
                            log_openai_stream_lifecycle(
                                jcode_base::logging::LogLevel::Info,
                                "attempt_success",
                                vec![
                                    ("model", model_for_transport.clone()),
                                    ("attempt", (attempt + 1).to_string()),
                                    ("transport", transport_label.to_string()),
                                    (
                                        "elapsed_ms",
                                        attempt_started.elapsed().as_millis().to_string(),
                                    ),
                                ],
                            );
                            if use_websocket {
                                record_websocket_success(
                                    &websocket_cooldowns,
                                    &websocket_failure_streaks,
                                    &model_for_transport,
                                )
                                .await;
                            }
                            return;
                        }
                        Err(OpenAIStreamFailure::FallbackToHttps(error)) => {
                            let elapsed_ms = attempt_started.elapsed().as_millis();
                            let reason = summarize_websocket_fallback_reason(&error.to_string());
                            let fallback_reason =
                                classify_websocket_fallback_reason(&error.to_string());
                            log_openai_stream_lifecycle(
                                jcode_base::logging::LogLevel::Warn,
                                "fallback_to_https",
                                vec![
                                    ("model", model_for_transport.clone()),
                                    ("attempt", (attempt + 1).to_string()),
                                    ("transport", transport_label.to_string()),
                                    ("reason", reason.to_string()),
                                    ("fallback_reason", fallback_reason.summary().to_string()),
                                    ("elapsed_ms", elapsed_ms.to_string()),
                                ],
                            );
                            jcode_base::logging::warn(&format!(
                                "WebSocket fallback after {}ms: {}",
                                elapsed_ms, error
                            ));
                            emit_status_detail(&tx, format!("https fallback: {}", reason)).await;
                            if saw_output {
                                // Partial output already reached the consumer
                                // before the websocket fault; roll it back so
                                // the HTTPS replay renders cleanly instead of
                                // duplicating.
                                let _ = tx
                                    .send(Ok(StreamEvent::RetryRollback {
                                        attempt: attempt + 2,
                                        max: MAX_RETRIES,
                                    }))
                                    .await;
                            }
                            force_https_for_request = true;
                            if let Some(notice) = retry_diagnostics.record(&format!("{error:#}")) {
                                emit_status_detail(&tx, notice).await;
                            }
                            skip_backoff_once = true;
                            if matches!(transport_mode, OpenAITransportMode::Auto) {
                                let (streak, cooldown) = record_websocket_fallback(
                                    &websocket_cooldowns,
                                    &websocket_failure_streaks,
                                    &model_for_transport,
                                    fallback_reason,
                                )
                                .await;
                                jcode_base::logging::warn(&format!(
                                    "OpenAI websocket backoff for model='{}': reason='{}' streak={} cooldown={}s",
                                    model_for_transport,
                                    fallback_reason.summary(),
                                    streak,
                                    cooldown.as_secs()
                                ));
                            }
                            // A failed fresh attempt never published its socket.
                            // Persistent reuse already invalidates under its own
                            // lock. Clearing here could erase a replacement
                            // connection successfully published by another turn.
                            last_error = Some(error);
                            continue;
                        }
                        Err(
                            OpenAIStreamFailure::Other(error)
                            | OpenAIStreamFailure::TenantPlanRejected(error),
                        ) => {
                            let overload_notice = retry_diagnostics.record(&format!("{error:#}"));
                            let elapsed_ms = attempt_started.elapsed().as_millis();
                            // Full anyhow chain ({:#}) so a send-level transport
                            // cause wrapped behind `.context("Failed to send
                            // request to OpenAI API")` (e.g. TLS BadRecordMac) is
                            // visible to the retry classifier.
                            let error_str = format!("{error:#}").to_lowercase();
                            let hint =
                                jcode_provider_core::retry_after::retry_after_from_error(&error);
                            if is_retryable_error_with_hint(&error_str, hint)
                                && attempt + 1 < MAX_RETRIES
                            {
                                if saw_output {
                                    // Partial output already reached the
                                    // consumer; roll it back so the retried
                                    // response replays cleanly instead of
                                    // duplicating.
                                    let _ = tx
                                        .send(Ok(StreamEvent::RetryRollback {
                                            attempt: attempt + 2,
                                            max: MAX_RETRIES,
                                        }))
                                        .await;
                                }
                                log_openai_stream_lifecycle(
                                    jcode_base::logging::LogLevel::Warn,
                                    "retry_scheduled",
                                    vec![
                                        ("model", model_for_transport.clone()),
                                        ("attempt", (attempt + 1).to_string()),
                                        ("next_attempt", (attempt + 2).to_string()),
                                        ("transport", transport_label.to_string()),
                                        ("error", error.to_string()),
                                        ("elapsed_ms", elapsed_ms.to_string()),
                                    ],
                                );
                                // A durable UI notice is a transcript fence. It
                                // must follow rollback of this failed attempt.
                                if let Some(notice) = overload_notice {
                                    emit_status_detail(&tx, notice).await;
                                }
                                jcode_base::logging::info(&format!(
                                    "Transient error after {}ms, will retry: {}",
                                    elapsed_ms, error
                                ));
                                next_retry_delay = hint;
                                last_error = Some(error);
                                continue;
                            }
                            log_openai_stream_lifecycle(
                                jcode_base::logging::LogLevel::Error,
                                "attempt_failed",
                                vec![
                                    ("model", model_for_transport.clone()),
                                    ("attempt", (attempt + 1).to_string()),
                                    ("transport", transport_label.to_string()),
                                    ("will_retry", "false".to_string()),
                                    ("error", error.to_string()),
                                    ("elapsed_ms", elapsed_ms.to_string()),
                                ],
                            );
                            if let Some(notice) = overload_notice {
                                emit_status_detail(&tx, notice).await;
                            }
                            // A tool schema OpenAI rejects fails every turn, not
                            // just this one, and one bad construct invalidates
                            // the whole catalog (#446, #543, #687, #711, #713).
                            // Learn what it refused so the user's next request
                            // omits it, instead of every request failing until
                            // a release adds the keyword to a list. Learning,
                            // not retrying: this loop owns its own retry and
                            // backoff, and a second retry inside it would double
                            // attempts against a possibly rate-limited endpoint.
                            let error = match jcode_schema_dialect::learn_from_error(
                                &error.to_string(),
                                &jcode_schema_dialect::registry::OPENAI,
                            ) {
                                Some(explanation) => {
                                    jcode_base::logging::warn(&format!(
                                        "OpenAI tool-schema rejection: {explanation}"
                                    ));
                                    error.context(explanation)
                                }
                                None => error,
                            };
                            let _ = tx.send(Err(retry_diagnostics.annotate(error))).await;
                            return;
                        }
                    }
                }

                // All retries exhausted
                if let Some(e) = last_error {
                    log_openai_stream_lifecycle(
                        jcode_base::logging::LogLevel::Error,
                        "retries_exhausted",
                        vec![
                            ("model", model_for_transport.clone()),
                            ("max_attempts", MAX_RETRIES.to_string()),
                            ("error", e.to_string()),
                        ],
                    );
                    let _ = tx
                        .send(Err(retry_diagnostics.annotate(anyhow::anyhow!(
                            "Failed after {} retries: {}",
                            MAX_RETRIES,
                            e
                        ))))
                        .await;
                }
            };

            // Transport waits observe consumer closure. Do not cancel this
            // entire future: an OAuth refresh must finish its rotated-token
            // persistence and in-memory commit even if its consumer leaves.
            let result = AssertUnwindSafe(stream_task).catch_unwind().await;

            if let Err(panic_payload) = result {
                let msg = if let Some(text) = panic_payload.downcast_ref::<&str>() {
                    (*text).to_string()
                } else if let Some(text) = panic_payload.downcast_ref::<String>() {
                    text.clone()
                } else {
                    "unknown panic".to_string()
                };
                jcode_base::logging::error(&format!(
                    "OpenAI provider stream task panicked: {}",
                    msg
                ));
                let _ = panic_tx
                    .send(Err(anyhow::anyhow!(
                        "OpenAI provider stream task panicked: {}",
                        msg
                    )))
                    .await;
            }
        });

        Ok(Box::pin(ReceiverStream::new(rx)))
    }

    fn name(&self) -> &str {
        "openai"
    }

    fn on_auth_changed(&self) {
        self.reload_credentials_now();
    }

    fn model(&self) -> String {
        // Use try_read to avoid blocking - fall back to default if locked
        self.model
            .try_read()
            .map(|m| m.clone())
            .unwrap_or_else(|_| DEFAULT_MODEL.to_string())
    }

    fn supports_image_input(&self) -> bool {
        !is_chatgpt_web_model(&self.model())
    }

    fn supports_video_input(&self) -> bool {
        !self.is_browser_only() && jcode_base::message::video::astra(&self.model())
    }

    fn supports_deferred_tools(&self) -> bool {
        let model = self.model();
        !is_chatgpt_web_model(&model) && model_supports_additional_tools(&model)
    }

    fn set_model(&self, model: &str) -> Result<()> {
        self.select_model(model)
    }

    fn catalog_default_pending(&self) -> bool {
        self.catalog_default.pending()
    }

    fn mark_catalog_default_for(&self, model: &str) {
        if let Ok(current) = self.model.try_read()
            && *current == model
        {
            self.catalog_default.set_pending(true);
        }
    }

    fn available_models(&self) -> Vec<&'static str> {
        if self.is_browser_only() {
            return vec![CHATGPT_WEB_MODEL];
        }
        jcode_provider_core::ALL_OPENAI_MODELS.to_vec()
    }

    fn available_models_for_switching(&self) -> Vec<String> {
        if self.is_browser_only() {
            return vec![CHATGPT_WEB_MODEL.to_string()];
        }
        let mut models =
            jcode_base::provider::cached_openai_model_ids_for_scope(&self.catalog_scope())
                .unwrap_or_else(|| vec![self.model()]);
        if !models.iter().any(|model| model == CHATGPT_WEB_MODEL) {
            models.insert(0, CHATGPT_WEB_MODEL.to_string());
        }
        // Platform-API-only GPT Pro models are absent from the Codex OAuth
        // catalog by design; surface them whenever an OPENAI_API_KEY exists.
        if jcode_base::provider::openai_platform_api_key_configured() {
            for pro in jcode_provider_core::OPENAI_API_ONLY_PRO_MODELS {
                if !models.iter().any(|model| model == pro) {
                    models.push((*pro).to_string());
                }
            }
        }
        models
    }

    fn available_models_display(&self) -> Vec<String> {
        self.available_models_for_switching()
    }

    fn model_capabilities_need_refresh(&self) -> bool {
        if self.is_browser_only()
            || !self
                .credentials
                .try_read()
                .is_ok_and(|creds| Self::is_chatgpt_mode(&creds))
        {
            return false;
        }
        let model = jcode_provider_core::model_id::canonical(&self.model());
        if is_chatgpt_web_model(&model) {
            return false;
        }
        let tiers = self
            .model_service_tiers
            .read()
            .unwrap_or_else(|p| p.into_inner());
        !tiers.contains_key(&model)
            && !tiers.contains_key(jcode_provider_core::model_id::slash_base(&model))
    }

    async fn prefetch_models(&self) -> Result<()> {
        self.prefetch_model_catalog().await
    }

    fn reasoning_effort(&self) -> Option<String> {
        self.effective_effort_for_model(&self.model())
    }

    fn set_reasoning_effort(&self, effort: &str) -> Result<()> {
        let requested = effort.trim().to_ascii_lowercase();
        if !requested.is_empty()
            && requested != "persistent"
            && jcode_provider_core::canonical_reasoning_effort(&requested).is_none()
            && !jcode_base::prompt::is_swarm_effort(&requested)
        {
            anyhow::bail!(
                "Unsupported OpenAI reasoning effort '{}'; expected none|minimal|low|medium|high|xhigh|max|persistent|swarm",
                effort
            );
        }
        let normalized = Self::normalize_reasoning_effort(effort);
        if let Some(requested) = normalized.as_deref()
            && !jcode_base::prompt::is_swarm_effort(requested)
        {
            let available = self.available_efforts();
            if !available.contains(&requested) {
                anyhow::bail!(
                    "OpenAI reasoning effort '{}' is not supported by model '{}' (available: {})",
                    requested,
                    self.model(),
                    available
                        .into_iter()
                        .filter(|effort| !jcode_base::prompt::is_swarm_effort(effort))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
        }
        match self.reasoning_effort.write() {
            Ok(mut guard) => {
                *guard = normalized;
                Ok(())
            }
            Err(poisoned) => {
                *poisoned.into_inner() = normalized;
                Ok(())
            }
        }
    }

    fn available_efforts(&self) -> Vec<&'static str> {
        self.efforts_for_model(&self.model())
    }

    fn service_tier(&self) -> Option<String> {
        self.effective_service_tier(&self.model())
    }

    fn native_compaction_mode(&self) -> Option<String> {
        Some(self.native_compaction_mode.as_str().to_string())
    }

    fn native_compaction_threshold_tokens(&self) -> Option<usize> {
        (self.native_compaction_mode != OpenAINativeCompactionMode::Off)
            .then_some(self.native_compaction_threshold_tokens)
    }

    fn set_service_tier(&self, service_tier: &str) -> Result<()> {
        let normalized = Self::normalize_service_tier(service_tier)?;
        if normalized
            .as_deref()
            .is_some_and(|tier| !self.supports_service_tier(&self.model(), tier))
        {
            anyhow::bail!(
                "Service tier '{}' is not supported for OpenAI model '{}'. Available tiers: {} (or off)",
                service_tier,
                self.model(),
                self.available_service_tiers().join(", ")
            );
        }
        let mut guard = self
            .service_tier
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = normalized;
        Ok(())
    }

    fn available_service_tiers(&self) -> Vec<&'static str> {
        let model = self.model();
        ["priority", "ultrafast", "flex"]
            .into_iter()
            .filter(|tier| self.supports_service_tier(&model, tier))
            .collect()
    }

    fn transport(&self) -> Option<String> {
        if is_chatgpt_web_model(&self.model()) {
            return Some("browser".to_string());
        }
        match self.transport_mode.try_read() {
            Ok(mode) => Some(mode.as_str().to_string()),
            Err(error) => {
                jcode_base::logging::debug(&format!(
                    "OpenAI transport query deferred while settings are in use: {error}"
                ));
                None
            }
        }
    }

    fn set_transport(&self, transport: &str) -> Result<()> {
        if is_chatgpt_web_model(&self.model()) {
            if transport.trim().eq_ignore_ascii_case("browser") {
                return Ok(());
            }
            anyhow::bail!(
                "The '{}' model always uses the browser transport; available transport: browser",
                CHATGPT_WEB_MODEL
            );
        }
        let mode = match transport.trim().to_ascii_lowercase().as_str() {
            "auto" => OpenAITransportMode::Auto,
            "https" | "http" | "sse" => OpenAITransportMode::HTTPS,
            "websocket" | "ws" | "wss" => OpenAITransportMode::WebSocket,
            other => anyhow::bail!(
                "Unknown transport '{}'. Use: auto, https, or websocket.",
                other
            ),
        };
        match self.transport_mode.try_write() {
            Ok(mut guard) => {
                let clears_persistent_chain = matches!(mode, OpenAITransportMode::HTTPS);
                *guard = mode;
                drop(guard);
                if clears_persistent_chain {
                    self.clear_persistent_ws_try(
                        "switching OpenAI transport to HTTPS invalidated the websocket chain",
                    );
                }
                Ok(())
            }
            Err(_) => Err(anyhow::anyhow!(
                "Cannot change transport while a request is in progress"
            )),
        }
    }

    fn available_transports(&self) -> Vec<&'static str> {
        if is_chatgpt_web_model(&self.model()) {
            return vec!["browser"];
        }
        vec!["auto", "https", "websocket"]
    }

    fn supports_compaction(&self) -> bool {
        true
    }

    fn uses_jcode_compaction(&self) -> bool {
        is_chatgpt_web_model(&self.model())
            || self.native_compaction_mode != OpenAINativeCompactionMode::Auto
            || self.auto_compaction_suspended.load(AtomicOrdering::Relaxed)
    }

    async fn native_compact(
        &self,
        messages: &[ChatMessage],
        existing_summary_text: Option<&str>,
        existing_openai_encrypted_content: Option<&str>,
    ) -> Result<jcode_provider_core::NativeCompactionResult> {
        self.native_compact_request(
            messages,
            existing_summary_text,
            existing_openai_encrypted_content,
        )
        .await
    }

    fn context_window(&self) -> usize {
        let model = self.model();
        jcode_provider_core::context_limit_for_model_with_provider(&model, Some(self.name()))
            .unwrap_or(jcode_provider_core::DEFAULT_CONTEXT_LIMIT)
    }

    fn fork(&self) -> Arc<dyn Provider> {
        // Settings are snapshots, not shared locks like the transport state.
        fn fork_setting<T: Clone>(source: &StdRwLock<T>) -> StdRwLock<T> {
            let value = source.read().unwrap_or_else(|p| p.into_inner());
            StdRwLock::new(value.clone())
        }

        let model = self.model();
        let mode = self.credential_mode_snapshot();
        let credentials = match self.credentials.try_read() {
            Ok(credentials) => Some(credentials.clone()),
            Err(error) => {
                jcode_base::logging::debug(&format!("OpenAI fork loading credentials from account storage: {error}"));
                match self.load_selected_credentials(mode) {
                    Ok(credentials) => Some(credentials.into()),
                    Err(error) => {
                        jcode_base::logging::warn(&format!("OpenAI fork cannot load credentials, authentication will be required: {error:#}"));
                        None
                    }
                }
            }
        }
            .unwrap_or_else(|| CodexCredentials {
                access_token: String::new(),
                refresh_token: String::new(),
                id_token: None,
                account_id: None,
                expires_at: None,
            }.into()).with_binding(self.oauth_account_scope());
        Arc::new(OpenAIProvider {
            client: self.client.clone(),
            oauth_account: Arc::clone(&credentials.binding),
            credentials: Arc::new(RwLock::new(credentials)),
            credential_mode: Arc::new(RwLock::new(mode)),
            model: Arc::new(RwLock::new(model)),
            catalog_default: self.catalog_default.clone(),
            prompt_cache_key: self.prompt_cache_key.clone(),
            cache_session_id: fork_setting(&self.cache_session_id),
            prompt_cache_retention: self.prompt_cache_retention.clone(),
            max_output_tokens: self.max_output_tokens,
            // Copy the raw stored effort (not the surfaced effective value) so
            // a fork that later switches models does not inherit another
            // model's default as if the user had chosen it.
            reasoning_effort: Arc::new(fork_setting(&self.reasoning_effort)),
            model_reasoning_efforts: Arc::new(fork_setting(&self.model_reasoning_efforts)),
            model_service_tiers: Arc::new(fork_setting(&self.model_service_tiers)),
            service_tier: Arc::new(fork_setting(&self.service_tier)),
            native_compaction_mode: self.native_compaction_mode,
            native_compaction_threshold_tokens: self.native_compaction_threshold_tokens,
            auto_compaction_suspended: AtomicBool::new(false),
            transport_mode: Arc::clone(&self.transport_mode),
            websocket_cooldowns: Arc::clone(&self.websocket_cooldowns),
            websocket_failure_streaks: Arc::clone(&self.websocket_failure_streaks),
            persistent_ws: Arc::new(Mutex::new(None)),
            prewarm: Arc::new(openai_websocket_prewarm::PrewarmSlot::default()),
            chatgpt_web: Arc::new(chatgpt_web::ChatGptWebState::new()),
            browser_only: Arc::new(AtomicBool::new(self.is_browser_only())),
        })
    }

    async fn invalidate_credentials(&self) {
        let mode = *self.credential_mode.read().await;
        if let Ok(credentials) = self.load_selected_credentials(mode) {
            let mut guard = self.credentials.write().await;
            openai_credentials::adopt_stored(&mut guard, credentials);
            self.browser_only.store(false, AtomicOrdering::Release);
            drop(guard);
            self.reload_cached_reasoning_efforts();
        }

        self.clear_persistent_ws("credentials invalidated").await;
    }
}
