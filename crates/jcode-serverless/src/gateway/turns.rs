//! Durable live-turn execution, crash recovery, and transcript persistence.

use super::*;
use anyhow::{Context, bail};

#[cfg(test)]
#[path = "turns_tests.rs"]
mod tests;

#[derive(serde::Serialize, serde::Deserialize, Default)]
pub(super) struct StoredTranscript {
    pub(super) turns: Vec<StoredTurn>,
    // Written atomically with the last reply. Never infer identity from prompt text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_served_account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_served_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) context: Option<TurnContext>,
    /// The client's view omits tool rounds executed inside the gateway. Match
    /// this baseline before extending authoritative native history next turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) relay_history: Option<Vec<serde_json::Value>>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct StoredTurn {
    pub(super) prompt: String,
    pub(super) response: String,
}

/// Worker inference uses a client-supplied model description, not a native
/// serving receipt. Never treat a route, transcript prompt or usage cost as one.
fn receipt_model<'a>(provider: &str, model: &'a str) -> Option<&'a str> {
    (matches!(provider, "anthropic" | "openai") && valid_served_model(model)).then_some(model)
}

fn load_transcript(ctx: &TenantContext, session_id: &str) -> Result<StoredTranscript> {
    let rel = format!("sessions/{session_id}.json");
    match ctx.store().read_scoped(&rel) {
        Ok(bytes) => serde_json::from_slice(&bytes).context("decode stored transcript"),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(StoredTranscript::default())
        }
        Err(error) => Err(error).context("read stored transcript"),
    }
}

/// Read-only reattachment after a broken stream. Never return a continuation
/// token, start an executor, or substitute another turn's last response.
pub(super) async fn handle_result(
    stream: &mut TcpStream,
    ctx: &TenantContext,
    method: &str,
    session_id: &str,
    turn_id: &str,
    include_served_model: bool,
    metrics: &Arc<StdMutex<GatewayMetrics>>,
) -> Result<()> {
    if method != "GET" {
        return respond(
            stream,
            "405 Method Not Allowed",
            "text/plain",
            b"method not allowed",
        )
        .await;
    }
    if !valid_session_id(session_id) || !valid_session_id(turn_id) {
        return respond(stream, "400 Bad Request", "text/plain", b"invalid id").await;
    }
    let registry = metrics
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .cancellations
        .clone();
    let (status, body) = if let Some(mut progress) =
        registry.result_progress(ctx.tenant_id().as_key(), session_id, turn_id)
    {
        if !include_served_model {
            progress.served_model = None;
        }
        ("202 Accepted", serde_json::to_vec(&progress)?)
    } else {
        let transcript = load_transcript(ctx, session_id)?;
        let Some(last) = transcript
            .turns
            .last()
            .filter(|_| transcript.last_turn_id.as_deref() == Some(turn_id))
        else {
            return respond(stream, "404 Not Found", "text/plain", b"no matching result").await;
        };
        let mut result = serde_json::json!({
            "session_id": session_id, "turn_id": turn_id,
            "response": last.response, "served_account": transcript.last_served_account,
        });
        if include_served_model
            && let Some(model) = transcript
                .last_served_model
                .filter(|m| valid_served_model(m))
        {
            result["served_model"] = model.into();
        }
        ("200 OK", serde_json::to_vec(&result)?)
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(&body).await?;
    Ok(())
}

fn validate_checkpoint(ctx: &TenantContext, cp: &TurnCheckpoint) -> Result<()> {
    anyhow::ensure!(
        ctx.tenant_id().as_key() == cp.tenant_id && valid_session_id(&cp.session_id),
        "invalid checkpoint scope"
    );
    Ok(())
}

fn store_checkpoint(ctx: &TenantContext, checkpoint: &TurnCheckpoint) -> Result<()> {
    validate_checkpoint(ctx, checkpoint)?;
    let rel = format!("sessions/{}.checkpoint.json", checkpoint.session_id);
    ctx.store()
        .replace_scoped(rel, &serde_json::to_vec(checkpoint)?)
        .context("persist turn checkpoint")?;
    Ok(())
}

/// A tool can have external effects before the first live event. Consume the
/// queue identity under the session lease, not in the asynchronous event sink.
fn seal_dispatch(ctx: &TenantContext, checkpoint: &TurnCheckpoint, in_flight: bool) -> Result<()> {
    store_checkpoint(
        ctx,
        &TurnCheckpoint {
            pending_dispatch: None,
            pending_turn_id: None,
            in_flight,
            updated_at_unix_s: now_unix_s(),
            ..checkpoint.clone()
        },
    )
}

fn store_result(
    ctx: &TenantContext,
    checkpoint: &TurnCheckpoint,
    mut transcript: StoredTranscript,
    result: TurnResult,
) -> Result<super::session_usage::CompletedTurn> {
    validate_checkpoint(ctx, checkpoint)?;
    transcript.relay_history = checkpoint.context.as_ref().map(|context| {
        let mut history = context.history.clone();
        history.push(context.current_message.clone().unwrap_or_else(|| {
            serde_json::json!({
                "role": "user",
                "content": [{"type": "text", "text": checkpoint.prompt}],
            })
        }));
        history.push(serde_json::json!({
            "role": "assistant",
            "content": [{"type": "text", "text": result.response}],
        }));
        history
    });
    transcript.last_turn_id = checkpoint.pending_turn_id.clone();
    transcript.last_served_account = result.served_account;
    transcript.last_served_model = result
        .usage
        .as_ref()
        .and_then(|usage| receipt_model(&checkpoint.provider, &usage.model))
        .map(str::to_owned);
    transcript.context = result.context;
    transcript.turns.push(StoredTurn {
        prompt: checkpoint.prompt.clone(),
        response: result.response,
    });
    let rel = format!("sessions/{}.json", checkpoint.session_id);
    ctx.store()
        .replace_scoped(rel, &serde_json::to_vec(&transcript)?)
        .context("persist turn transcript")?;
    seal_dispatch(ctx, checkpoint, false)?;
    Ok(super::session_usage::CompletedTurn {
        tenant: ctx.tenant_id().as_key().to_owned(),
        session: checkpoint.session_id.clone(),
        provider: checkpoint.provider.clone(),
        count: transcript.turns.len(),
        usage: result.usage,
    })
}

/// Turns submitted without an ID must use the same registry key after recovery.
fn cancellation_token(turn_id: Option<&str>) -> &str {
    turn_id.unwrap_or("")
}

pub(super) async fn resume_checkpoint(
    ctx: TenantContext,
    checkpoint: TurnCheckpoint,
    executor: &TurnExecutor,
    admission: Option<&TurnAdmission>,
    metrics: &StdMutex<GatewayMetrics>,
) -> Result<super::session_usage::CompletedTurn> {
    validate_checkpoint(&ctx, &checkpoint)?;
    anyhow::ensure!(checkpoint.can_dispatch(), "checkpoint not safe to dispatch");
    let lease =
        handoff::Lease::acquire(&ctx, &checkpoint.session_id)?.context("session already owned")?;
    // Inventory is a snapshot. A new submission may have replaced it before
    // this task got the lease, including an identical prompt in the same second.
    let saved: TurnCheckpoint = serde_json::from_slice(&ctx.store().read_scoped(format!(
        "sessions/{}.checkpoint.json",
        checkpoint.session_id
    ))?)?;
    validate_checkpoint(&ctx, &saved)?;
    anyhow::ensure!(
        saved.can_dispatch()
            && saved.pending_dispatch == checkpoint.pending_dispatch
            && saved.session_id == checkpoint.session_id
            && saved.provider == checkpoint.provider,
        "stale checkpoint"
    );
    let checkpoint = saved;
    let token = cancellation_token(checkpoint.pending_turn_id.as_deref());
    let mut request = TurnRequest {
        plan_title: None,
        context: checkpoint.context.clone(),
        prompt: checkpoint.prompt.clone(),
        provider: checkpoint.provider.clone(),
    };
    if let Err(warning) = request.guard_chat_keys() {
        seal_dispatch(&ctx, &checkpoint, false)?;
        bail!(warning);
    }
    lease.admit(token, None).await?;
    let transcript = load_transcript(&ctx, &checkpoint.session_id)?;
    // Register the original cancellation identity before waiting for admission.
    let mut active = {
        let mut m = metrics.lock().unwrap_or_else(|e| e.into_inner());
        let active =
            m.cancellations
                .register(&checkpoint.tenant_id, &checkpoint.session_id, token)?;
        m.active_turns += 1;
        m.total_turns += 1;
        active
    };
    let result = tokio::select! {
        biased;
        _ = active.signal.wait_for(|cancelled| *cancelled) => Err(anyhow::anyhow!("turn explicitly cancelled")),
        result = async {
            let _guard = match admission {
                Some(acquire) => Some(acquire(ctx.clone(), checkpoint.session_id.clone()).await?),
                None => None,
            };
            seal_dispatch(&ctx, &checkpoint, true)?;
            super::usage::meter(&ctx, super::cancellation::with_live_progress(active.progress.clone(), async {
                metrics.lock().unwrap_or_else(|e| e.into_inner()).resumed_on_boot += 1;
                executor(ctx.clone(), checkpoint.session_id.clone(), request).await
            })).await
        } => result,
    };
    {
        let mut m = metrics.lock().unwrap_or_else(|e| e.into_inner());
        m.active_turns = m.active_turns.saturating_sub(1);
        m.turn_finished(&checkpoint.tenant_id, &checkpoint.session_id, now_unix_s());
        m.failed_turns += u64::from(result.is_err());
    }
    if result.is_err() {
        seal_dispatch(&ctx, &checkpoint, false)?;
    }
    let result = result.context("resume checkpoint execution")?;
    store_result(&ctx, &checkpoint, transcript, result)
}

async fn execute_turn(
    ctx: &TenantContext,
    session_id: &str,
    req: &TurnRequest,
    executor: Option<TurnExecutor>,
) -> Result<TurnResult> {
    if let Some(executor) = executor {
        return executor(ctx.clone(), session_id.to_string(), req.clone()).await;
    }
    anyhow::ensure!(
        req.context.is_none(),
        "native conversation context requires an agent executor"
    );
    let crate::CredentialTransport::AuthProxy { endpoint, grant } = ctx.transport() else {
        bail!("missing auth proxy transport");
    };
    let proxy_addr = endpoint.strip_prefix("http://").unwrap_or(endpoint);
    let mut proxy_sock = TcpStream::connect(proxy_addr)
        .await
        .context("connect auth proxy")?;
    let upstream_body = serde_json::json!({ "prompt": req.prompt }).to_string();
    let http_req = format!(
        "POST /v1/messages HTTP/1.1\r\nHost: {proxy_addr}\r\n{}: {}\r\n{}: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        GRANT_HEADER,
        grant.expose(),
        crate::auth_proxy::PROVIDER_HEADER,
        req.provider,
        upstream_body.len(),
        upstream_body
    );
    proxy_sock.write_all(http_req.as_bytes()).await?;
    proxy_sock.flush().await?;
    let mut raw_resp = String::new();
    proxy_sock.read_to_string(&mut raw_resp).await?;
    let (head, body) = raw_resp
        .split_once("\r\n\r\n")
        .context("malformed auth proxy response")?;
    anyhow::ensure!(head.starts_with("HTTP/1.1 200"), "auth proxy rejected turn");
    Ok(TurnResult {
        usage: None,
        served_account: None,
        response: body.to_string(),
        context: None,
    })
}

/// Save only the client-facing summary, and only after the response was written.
pub(super) struct TurnErrorSink<'a> {
    pub(super) tenant: &'a str,
    pub(super) session: &'a str,
    pub(super) metrics: &'a StdMutex<GatewayMetrics>,
}
impl TurnErrorSink<'_> {
    pub(super) async fn plain(
        &self,
        stream: &mut TcpStream,
        status: &str,
        message: &str,
    ) -> Result<()> {
        self.send(stream, status, "text/plain", message.as_bytes(), message)
            .await
    }
    pub(super) async fn send(
        &self,
        stream: &mut TcpStream,
        status: &str,
        content_type: &str,
        body: &[u8],
        summary: &str,
    ) -> Result<()> {
        respond(stream, status, content_type, body).await?;
        self.record(status, summary);
        Ok(())
    }
    pub(super) fn record(&self, status: &str, summary: &str) {
        self.metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .session_usage
            .served_error(self.tenant, self.session, status, summary);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_live_turn(
    stream: &mut TcpStream,
    ctx: &TenantContext,
    session_id: &str,
    body: &[u8],
    turn_id: Option<&str>,
    client_version: Option<&str>,
    client_os: Option<&str>,
    admission: Option<TurnAdmission>,
    executor: Option<TurnExecutor>,
    supersede_stale: Option<&str>,
    stream_events: bool,
    recovery_events: bool,
    migration: handoff::Headers,
    metrics: Arc<StdMutex<GatewayMetrics>>,
) -> Result<()> {
    let errors = TurnErrorSink {
        tenant: ctx.tenant_id().as_key(),
        session: session_id,
        metrics: &metrics,
    };
    let Ok(mut req) = serde_json::from_slice::<TurnRequest>(body) else {
        return errors
            .plain(stream, "400 Bad Request", "invalid turn json")
            .await;
    };
    // A handoff resumes already committed work, not a fresh chat submission.
    if migration.resume.is_none()
        && let Err(warning) = req.guard_chat_keys()
    {
        return respond(stream, "400 Bad Request", "text/plain", warning.as_bytes()).await;
    }
    if turn_id.is_some_and(|id| !valid_session_id(id)) {
        return errors
            .plain(stream, "400 Bad Request", "invalid turn id")
            .await;
    }
    let _idle_turn = metrics
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .idle
        .track(ctx.tenant_id().as_key(), session_id, true);
    let cancellations = Arc::clone(
        &metrics
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .cancellations,
    );
    let (tenant_key, token) = (ctx.tenant_id().as_key(), cancellation_token(turn_id));
    let registered = if let Some(previous) = supersede_stale.filter(|id| {
        !token.is_empty() && *id != token && id.len() == 36 && uuid::Uuid::parse_str(id).is_ok()
    }) {
        cancellations
            .register_superseding(tenant_key, session_id, token, previous)
            .await
    } else {
        cancellations.register(tenant_key, session_id, token)
    };
    let mut active = match registered {
        Ok(active) => active,
        Err(_) => {
            return errors
                .plain(stream, "409 Conflict", "session already has an active turn")
                .await;
        }
    };
    active.progress.snapshot().recovery_events = recovery_events;
    let lease = match handoff::Lease::acquire(ctx, session_id) {
        Ok(Some(lease)) => lease,
        // Same wire response as a local owner so pre-handoff clients also
        // stop automatic continuation instead of switching providers.
        Ok(None) => {
            return errors
                .plain(stream, "409 Conflict", "session already has an active turn")
                .await;
        }
        Err(_) => {
            return errors
                .plain(
                    stream,
                    "500 Internal Server Error",
                    "session lease unavailable",
                )
                .await;
        }
    };
    let resume = migration.resume.as_deref().map(|receipt| (receipt, body));
    let Ok(resumed) = lease.admit(token, resume).await else {
        return errors
            .plain(stream, "409 Conflict", "invalid or unavailable handoff")
            .await;
    };
    let (req, resumed, prior_usage) = match resumed {
        Some(saved) => (saved.request, Some(saved.state), saved.usage),
        None => (req, None, None),
    };
    let outgoing = Arc::new(StdMutex::new(None));
    if resumed.is_some() {
        active.progress.snapshot().committed = true;
    }
    let drain = metrics
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .draining
        .clone();
    // Only migrate work that predates cutover. A fresh turn or resume that
    // reached an already draining fallback could otherwise migrate to itself
    // after every tool round, with no healthy successor to take over.
    let can_migrate =
        migration.enabled && !token.is_empty() && !drain.load(std::sync::atomic::Ordering::Acquire);
    let boundary = handoff::Boundary {
        drain,
        progress: Arc::clone(&active.progress),
        grant_expires: can_migrate.then_some(migration.grant_expires),
        resumed: resumed.into(),
        outgoing: outgoing.clone(),
    };
    let mut receipt = None;
    // Streaming turns commit to 200 + SSE now; the real status travels in the
    // terminal event. Everything before this point still uses plain errors.
    let mut events = if stream_events {
        stream
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nX-Jcode-Turn-Result: v1\r\nCache-Control: no-cache\r\nX-Accel-Buffering: no\r\nConnection: close\r\n\r\n",
            )
            .await?;
        stream.flush().await?;
        Some(super::turn_stream::Emitter::new(Arc::clone(
            &active.progress,
        )))
    } else {
        None
    };
    let started = Instant::now();
    // Clients older than the identity headers (<= 1.5.0) still announce their
    // version and OS in the "# Session Context" reminder they send.
    let reported = if client_version.is_none() || client_os.is_none() {
        super::client_identity::from_turn(&req)
    } else {
        Default::default()
    };
    let client_version = client_version.or(reported.version.as_deref());
    let client_os = client_os.or(reported.os);
    {
        let mut m = metrics.lock().unwrap_or_else(|e| e.into_inner());
        if migration.resume.is_none() {
            m.session_usage.submitted(
                ctx.tenant_id().as_key(),
                session_id,
                &req.prompt,
                client_version,
                client_os,
                req.plan_title.as_deref(),
            );
        }
        m.active_turns += 1;
        m.total_turns += 1;
    }
    let onboarding_store = (!ctx.tenant_id().is_local()).then_some(ctx.store());
    if let Some(dir) = onboarding_store
        && migration.resume.is_none()
    {
        super::onboarding::record_submission(dir, session_id, &req.provider, &req.prompt);
    }
    let checkpoint = TurnCheckpoint {
        tenant_id: ctx.tenant_id().as_key().to_string(),
        session_id: session_id.to_string(),
        context: req.context.clone(),
        prompt: req.prompt.clone(),
        provider: req.provider.clone(),
        // Never recover a consumed continuation by replaying the original prompt.
        in_flight: migration.resume.is_none(),
        pending_turn_id: turn_id.map(str::to_owned),
        pending_dispatch: (migration.resume.is_none()
            && req.provider != "worker"
            && admission.is_some())
        .then(|| uuid::Uuid::new_v4().to_string()),
        updated_at_unix_s: now_unix_s(),
    };
    let outcome_future = async {
        let transcript = load_transcript(ctx, session_id)
            .map_err(|error| ("500 Internal Server Error", error))?;
        store_checkpoint(ctx, &checkpoint).map_err(|error| ("500 Internal Server Error", error))?;
        let mut result = tokio::select! {
            biased;
            _ = active.signal.wait_for(|cancelled| *cancelled) => {
                // Do not recover an explicitly stopped turn after a restart.
                seal_dispatch(ctx, &checkpoint, false).map_err(|error| ("500 Internal Server Error", error))?;
                return Err(("409 Conflict", anyhow::anyhow!("turn explicitly cancelled")));
            }
            result = async {
                // Waiting for a draining generation is cancellable and not billable.
                let _guard = match admission {
                    Some(acquire) => Some(acquire(ctx.clone(), session_id.to_owned()).await?),
                    None => None,
                };
                if checkpoint.pending_dispatch.is_some() {
                    seal_dispatch(ctx, &checkpoint, true)?;
                }
                super::usage::meter(ctx, super::cancellation::with_live_progress(
                    Arc::clone(&active.progress),
                    boundary.run(execute_turn(ctx, session_id, &req, executor)),
                )).await
            } => {
                // A returned failure is terminal, not an interrupted process.
                // Boot recovery must not re-run the original prompt, even when
                // this client used a non-streaming submission.
                if result.is_err() {
                    seal_dispatch(ctx, &checkpoint, false).map_err(|error| ("500 Internal Server Error", error))?;
                }
                result.map_err(|error| {
                    let committed = active.progress.snapshot().observed_work();
                    if req.provider == "worker" && !committed && missing_worker_login(&error) {
                        return ("409 Conflict", anyhow::anyhow!(jcode_provider_core::failover::MISSING_PROVIDER));
                    }
                    execution_failure(error, committed)
                })?
            }
        };
        handoff::merge_usage(prior_usage, &mut result);
        let outgoing_state = outgoing.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(state) = outgoing_state {
            seal_dispatch(ctx, &checkpoint, false).map_err(|e| ("500 Internal Server Error", e))?;
            receipt = Some(
                lease
                    .publish(token, &req, body, state, result.usage)
                    .await
                    .map_err(|e| ("500 Internal Server Error", e))?,
            );
            return Ok((String::new(), 0, None, None));
        }
        // A worker fork may have used a different account after the last
        // coordinator inference. Keep the receipt consistent with live status.
        if let Some(account) = &active.progress.snapshot().served_account {
            result.served_account = Some(account.clone());
        }
        let response = result.response.clone();
        let served_account = result.served_account.clone();
        let served_usage = result
            .usage
            .as_ref()
            .map(|usage| (usage.model.clone(), usage.tokens));
        let turn = store_result(ctx, &checkpoint, transcript, result)
            .map_err(|error| ("500 Internal Server Error", error))?;
        let count = turn.count;
        metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .session_usage
            .record(turn);
        Ok((response, count, served_account, served_usage))
    };
    let outcome: std::result::Result<_, (&str, anyhow::Error)> = match events.as_mut() {
        Some(emitter) => emitter.drive(stream, outcome_future).await,
        None => outcome_future.await,
    };
    if let Some(token) = receipt {
        {
            let mut m = metrics.lock().unwrap_or_else(|e| e.into_inner());
            m.active_turns = m.active_turns.saturating_sub(1);
            m.turn_finished(ctx.tenant_id().as_key(), session_id, now_unix_s());
        }
        drop(active);
        drop(lease);
        let body = serde_json::json!({"handoff":token}).to_string();
        if let Some(emitter) = events.as_mut() {
            return emitter.finish(stream, "200 OK", &body).await;
        }
        return respond(stream, "200 OK", "application/json", body.as_bytes()).await;
    }
    let status = match &outcome {
        Ok(_) => "200 OK",
        Err((status, _)) => status,
    };
    {
        let mut m = metrics.lock().unwrap_or_else(|e| e.into_inner());
        m.active_turns = m.active_turns.saturating_sub(1);
        let finished_at = now_unix_s();
        m.turn_finished(ctx.tenant_id().as_key(), session_id, finished_at);
        if outcome.is_err() {
            m.failed_turns += 1;
        }
        if m.recent_turns.len() >= 50 {
            m.recent_turns.pop_front();
        }
        m.recent_turns.push_back(TurnSnapshot {
            tenant_id: ctx.tenant_id().as_key().to_string(),
            session_id: session_id.to_string(),
            provider: req.provider.clone(),
            latency_ms: started.elapsed().as_millis() as u64,
            ok: outcome.is_ok(),
            status: status.to_string(),
            at_unix_s: finished_at,
        });
    }
    {
        let storage_root = metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .storage_root
            .clone();
        let (served_account, served_model, tokens, error) = match &outcome {
            Ok((_, _, account, usage)) => (
                account.clone(),
                usage
                    .as_ref()
                    .map(|(model, _)| model.clone())
                    .filter(|m| !m.is_empty()),
                usage.as_ref().and_then(|(_, tokens)| *tokens),
                None,
            ),
            Err((_, error)) => (
                None,
                None,
                None,
                Some(client_error_body(&format!("{error:#}"))),
            ),
        };
        super::turn_log::append(
            std::path::Path::new(&storage_root),
            ctx.tenant_id().as_key(),
            session_id,
            &super::turn_log::TurnLogEntry {
                at_unix_s: now_unix_s(),
                provider: req.provider.clone(),
                requested_model: req
                    .context
                    .as_ref()
                    .and_then(|c| c.route.as_ref())
                    .map(|r| r.model.clone()),
                served_model,
                served_account,
                client_version: client_version.map(str::to_owned),
                client_os: client_os.map(str::to_owned),
                status: status.to_string(),
                error,
                tokens,
                latency_ms: started.elapsed().as_millis() as u64,
            },
        );
    }
    if let Some(dir) = onboarding_store {
        let (detail, turn) = match &outcome {
            Ok((_, count, _, _)) => (String::new(), Some(*count as u64)),
            Err((_, error)) => (client_error_body(&format!("{error:#}")), None),
        };
        super::onboarding::record_outcome(
            dir,
            session_id,
            status,
            &detail,
            started.elapsed().as_millis() as u64,
            turn,
        );
    }
    match outcome {
        Ok((response, turn_count, served_account, usage)) => {
            let mut out = serde_json::json!({
                "served_account": served_account,
                "session_id": session_id,
                "tenant_id": ctx.tenant_id().as_key(),
                "response": response,
                "turn_count": turn_count,
            });
            if let Some(model) = usage
                .as_ref()
                .and_then(|(model, _)| receipt_model(&req.provider, model))
            {
                out["served_model"] = model.into();
            }
            let out = out.to_string();
            if let Some(emitter) = events.as_mut() {
                return emitter.finish(stream, "200 OK", &out).await;
            }
            respond(stream, "200 OK", "application/json", out.as_bytes()).await
        }
        Err((status, error)) => {
            crate::gateway::oplog::log(format!("gateway turn failed ({status}): {error:#}"));
            // Only an ordinary pre-work quota rejection is a usage notice.
            // Downcasting through a terminal context would discard the stop.
            if status == "402 Payment Required"
                && let Some(exhausted) = error.downcast_ref::<super::usage::Exhausted>()
            {
                let body = serde_json::to_vec(exhausted)?;
                if let Some(emitter) = events.as_mut() {
                    errors.record(status, &exhausted.to_string());
                    return emitter
                        .finish(stream, status, &String::from_utf8_lossy(&body))
                        .await;
                }
                return errors
                    .send(
                        stream,
                        status,
                        "application/json",
                        &body,
                        &exhausted.to_string(),
                    )
                    .await;
            }
            let body = client_error_body(&format!("{error:#}"));
            let prompt = jcode_provider_core::parse_failover_prompt_message(&body);
            let summary = prompt
                .as_ref()
                .map(|p| p.reason.as_str())
                .unwrap_or_else(|| {
                    body.strip_prefix("turn execution or persistence failed: ")
                        .unwrap_or(&body)
                });
            if let Some(emitter) = events.as_mut() {
                errors.record(status, summary);
                return emitter.finish(stream, status, &body).await;
            }
            errors
                .send(stream, status, "text/plain", body.as_bytes(), summary)
                .await
        }
    }
}

/// Local route preconditions are distinct from upstream provider errors. These
/// messages also cross the agent's string-only error boundary and older relays
/// expect the exact missing-account message on a preflight conflict.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VaultRouteError {
    Missing,
    Exhausted,
    CoolingDown,
    PoolUnavailable,
    RevisionChanged,
}

impl VaultRouteError {
    fn message(self) -> &'static str {
        match self {
            Self::Missing => "selected serverless account is not in the uploaded vault",
            Self::Exhausted => "selected serverless account has exhausted its usage quota",
            Self::CoolingDown => "selected serverless account is cooling down",
            Self::PoolUnavailable => "no BYOK pool account currently available",
            Self::RevisionChanged => "AuthProxy routing revision changed during account selection",
        }
    }

    fn from_error(error: &anyhow::Error) -> Option<Self> {
        // Never promote an embedded reason in a provider, consent or stop envelope.
        let detail = error.to_string();
        [
            Self::Missing,
            Self::Exhausted,
            Self::CoolingDown,
            Self::PoolUnavailable,
            Self::RevisionChanged,
        ]
        .into_iter()
        .find(|kind| detail == kind.message())
    }
}

impl std::fmt::Display for VaultRouteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for VaultRouteError {}

/// v1.10.0 reports a missing active slot as exhaustion. Match only that
/// worker's complete single-note preflight, not mixed quota/auth errors,
/// wrapped provider prose, or a turn that has already produced a receipt.
fn missing_worker_login(error: &anyhow::Error) -> bool {
    let detail = format!("{error:#}");
    if detail == jcode_provider_core::failover::MISSING_PROVIDER {
        return true;
    }
    let Some(label) = detail
        .strip_prefix("No tokens/providers left: no usable provider right now. Anthropic/OpenAI usage may be exhausted and GitHub Copilot is not authenticated or currently unavailable. Details: ")
        .and_then(|note| note.strip_suffix(": not configured Use `/usage` to check limits and `/login <provider>` to re-authenticate."))
    else {
        return false;
    };
    matches!(
        label,
        "Anthropic"
            | "OpenAI"
            | "GitHub Copilot"
            | "Antigravity"
            | "Gemini"
            | "Cursor"
            | "AWS Bedrock"
            | "OpenRouter"
    )
}

fn execution_failure(error: anyhow::Error, committed: bool) -> (&'static str, anyhow::Error) {
    // A dispatched tool may already have changed the workspace. Losing its
    // receipt (now or in an earlier background task) is a session conflict,
    // not a transient upstream failure. Never infer this from provider prose.
    if error.is::<jcode_tool_types::UnknownToolOutcome>() {
        return (
            "409 Conflict",
            error.context(HOSTED_NO_REPLAY.trim_end_matches(':')),
        );
    }
    if committed {
        // A 429 here could trigger a whole-turn retry on an older client. Keep
        // the stop marker AND distinguish a local conflict from a broken gateway.
        // A provider can also report a definitive plan reset between two
        // rounds, before the vault has recorded the depleted account. A
        // generic 429, transport error or uncertain outcome is not proof.
        let status = if VaultRouteError::from_error(&error).is_some()
            || jcode_provider_core::is_definitive_usage_exhaustion(&format!("{error:#}"))
        {
            "409 Conflict"
        } else {
            "502 Bad Gateway"
        };
        return (
            status,
            error.context(HOSTED_NO_REPLAY.trim_end_matches(':')),
        );
    }
    if error.is::<super::usage::Exhausted>()
        && jcode_provider_core::recovery::turn_stop(&format!("{error:#}")).is_none()
    {
        return ("402 Payment Required", error);
    }
    (upstream_failure_status(&error), error)
}

/// HTTP status for a failed turn execution. Upstream rate-limit and quota
/// failures surface as 429 so clients classify them as rate limits and fail
/// over, instead of a generic 502 that only restores the prompt.
fn upstream_failure_status(error: &anyhow::Error) -> &'static str {
    let detail = format!("{error:#}").to_ascii_lowercase();
    if jcode_provider_core::recovery::turn_stop(&detail).is_some() {
        return "502 Bad Gateway";
    }
    if error.to_string() == jcode_provider_core::models::ChatGptModelUnavailable.to_string() {
        return "400 Bad Request";
    }
    if jcode_provider_core::parse_failover_prompt_message(&error.to_string()).is_some() {
        return "409 Conflict";
    }
    if let Some(route) = VaultRouteError::from_error(error) {
        return match route {
            VaultRouteError::Exhausted => "429 Too Many Requests",
            _ => "409 Conflict",
        };
    }
    if login_conflict(&detail).is_some()
        || detail.ends_with("selected serverless account is not in the uploaded vault")
        || detail.ends_with("selected serverless account is cooling down")
    {
        return "409 Conflict";
    }
    let has_code = |code: &str| {
        detail.match_indices(code).any(|(start, _)| {
            let bytes = detail.as_bytes();
            let end = start + code.len();
            (start == 0 || !bytes[start - 1].is_ascii_digit())
                && (end == bytes.len() || !bytes[end].is_ascii_digit())
        })
    };
    let rate_or_quota = [
        "too many requests",
        "rate limit",
        "rate_limit",
        "usage limit",
        "usage_limit",
        "quota",
        "credit balance",
    ]
    .iter()
    .any(|needle| detail.contains(needle))
        || has_code("429")
        || has_code("402");
    if rate_or_quota {
        "429 Too Many Requests"
    } else {
        "502 Bad Gateway"
    }
}

/// Older workers forward raw OAuth errors. A terminal rejection is a login
/// conflict, not a retryable gateway outage or an expired Jcode account.
fn login_conflict(lower: &str) -> Option<&'static str> {
    if lower.starts_with("auth proxy routing unavailable (403") {
        return Some(
            "Jcode could not access this session's logins. Reconnect to refresh the session, or use /login to sign in to Jcode again.",
        );
    }
    if lower.contains("openai refresh token was previously rejected")
        || (lower.contains("openai token refresh failed")
            && (jcode_provider_core::transport::has_rejected_oauth_grant(lower)
                || lower.contains("your session has ended")))
    {
        return Some(
            "OpenAI refresh token was previously rejected. Sign in again with /login openai, or choose another login with /model.",
        );
    }
    None
}

/// Build a client-facing error body that carries the upstream cause, with
/// credential-looking tokens redacted and length bounded.
fn client_error_body(detail: &str) -> String {
    // A nested stop can be past the length limit or inside a consent offer.
    // Promote it before redaction so older clients also see the wire marker.
    if let Some(stop) = jcode_provider_core::recovery::turn_stop(detail) {
        let marker = stop.marker();
        let summary = if detail.contains("[jcode-provider-failover]") {
            // A suppressed consent envelope is not safe to display as prose.
            marker.to_owned()
        } else if detail.starts_with(marker) {
            sanitized_error_detail(detail)
        } else {
            sanitized_error_detail(&format!("{marker} {detail}"))
        };
        return format!("turn execution or persistence failed: {summary}");
    }
    // This is a typed control message, not upstream error prose. Preserve its
    // JSON first line for the local consent UI rather than whitespace-folding
    // or truncating it. The reason still contains untrusted upstream error
    // prose, so redact and bound that field before serializing the envelope.
    if let Some(mut prompt) = jcode_provider_core::parse_failover_prompt_message(detail) {
        prompt.reason = sanitized_error_detail(&prompt.reason);
        return prompt.to_error_message();
    }

    // Keep the exact missing-account marker for the relay's one-time vault
    // repair. These other failures require user action, not another retry.
    let detail = if detail == VaultRouteError::PoolUnavailable.message() {
        "None of the accounts enabled for automatic switching are available. Check /account for usage and reset times, or select an account with /model."
    } else if detail.starts_with("Anthropic API error (403")
        && detail.contains("OAuth authentication is currently not allowed")
    {
        "This organization blocks Claude OAuth sign-in. Ask your administrator to allow it, or choose another login with /model."
    } else if detail.starts_with("auth proxy did not replace rejected credential")
        || detail.starts_with("auth proxy OAuth renewal unavailable")
    {
        if detail.contains("API keys are not supported") {
            "A platform API key cannot sign in to ChatGPT. Update Jcode and use /login to select ChatGPT or explicitly choose the separately billed OpenAI API key option."
        } else {
            "The provider rejected this login and Jcode could not refresh it. Sign in again with /login, or choose another account with /model."
        }
    } else {
        detail
    };
    format!(
        "turn execution or persistence failed: {}",
        sanitized_error_detail(detail)
    )
}

fn sanitized_error_detail(detail: &str) -> String {
    if let Some(reason) = login_conflict(&detail.to_ascii_lowercase()) {
        return match jcode_provider_core::recovery::turn_stop(detail) {
            Some(stop) => format!("{} {reason}", stop.marker()),
            None => reason.to_owned(),
        };
    }
    const MAX: usize = 600;
    let detail = jcode_provider_metadata::redact_key_tokens(detail);
    let redacted: Vec<String> = detail
        .split_whitespace()
        .map(|word| {
            let lower = word.to_ascii_lowercase();
            let looks_secret = lower.starts_with("sk-")
                || lower.starts_with("bearer")
                || lower.contains("api_key=")
                || lower.contains("token=")
                || (word.len() >= 32
                    && word
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)));
            if looks_secret {
                "[redacted]".to_string()
            } else {
                word.to_string()
            }
        })
        .collect();
    let mut detail = redacted.join(" ");
    if detail.len() > MAX {
        let mut cut = MAX;
        while !detail.is_char_boundary(cut) {
            cut -= 1;
        }
        detail.truncate(cut);
        detail.push_str("...");
    }
    detail
}

#[cfg(test)]
mod client_error_body_tests {
    use super::{client_error_body, upstream_failure_status};

    #[test]
    fn rejected_worker_logins_are_conflicts_without_raw_errors_or_turn_replays() {
        for (error, hint) in [
            (
                r#"OpenAI token refresh failed: {"error":{"code":"refresh_token_reused","message":"private"}}"#,
                "/login openai",
            ),
            (
                "OpenAI token refresh failed: Your session has ended. private",
                "/login openai",
            ),
            (
                "auth proxy routing unavailable (403 Forbidden) private",
                "Reconnect",
            ),
        ] {
            assert_eq!(
                upstream_failure_status(&anyhow::anyhow!("{error}")),
                "409 Conflict"
            );
            let body = client_error_body(error);
            assert!(body.contains(hint) && !body.contains("private"), "{body}");
        }
        let stop =
            "hosted turn not replayable: OpenAI token refresh failed: refresh_token_reused private";
        let body = client_error_body(stop);
        assert!(body.contains("hosted turn not replayable:") && !body.contains("private"));
        let transient = "OpenAI token refresh failed: 503 Service Unavailable";
        assert_eq!(
            upstream_failure_status(&anyhow::anyhow!(transient)),
            "502 Bad Gateway"
        );
        assert!(!client_error_body(transient).contains("/login"));
    }

    #[test]
    fn first_login_errors_explain_the_required_action_without_upstream_payloads() {
        for (error, hint) in [
            ("no BYOK pool account currently available", "/account"),
            (
                "auth proxy did not replace rejected credential: 401 Unauthorized sk-secret",
                "/login",
            ),
            (
                "auth proxy OAuth renewal unavailable: 401 Unauthorized sk-secret",
                "/login",
            ),
            (
                "auth proxy did not replace rejected credential: API keys are not supported by this endpoint sk-secret",
                "separately billed",
            ),
            (
                "Anthropic API error (403 Forbidden): OAuth authentication is currently not allowed for this organization. sk-secret",
                "administrator",
            ),
        ] {
            let body = client_error_body(error);
            assert!(body.contains(hint), "{body}");
            assert!(!body.contains("sk-secret"));
            let stop = format!("hosted turn not replayable: {error}");
            assert!(client_error_body(&stop).contains("hosted turn not replayable"));
        }
    }

    #[test]
    fn hard_plan_limit_after_work_does_not_authorize_a_turn_retry() {
        use jcode_provider_core::recovery::{TurnStop, turn_stop};
        let detail = "Rate limited: The usage limit has been reached. Resets in 6d 20h 8m";
        for (committed, expected) in [(false, "429 Too Many Requests"), (true, "409 Conflict")] {
            let (status, error) = super::execution_failure(anyhow::anyhow!(detail), committed);
            assert_eq!(status, expected);
            let body = client_error_body(&format!("{error:#}"));
            assert!(body.ends_with(detail));
            assert_eq!(
                turn_stop(&body),
                committed.then_some(TurnStop::CommittedWork)
            );
        }
        let (status, error) =
            super::execution_failure(anyhow::anyhow!("tool outcome unknown: {detail}"), true);
        assert_eq!(status, "502 Bad Gateway");
        assert_eq!(turn_stop(&format!("{error:#}")), Some(TurnStop::Unknown));
    }

    #[test]
    fn structured_consent_preserves_route_while_sanitizing_reason() {
        let mut prompt = jcode_provider_core::ProviderFailoverPrompt {
            from_provider: "claude".into(),
            from_label: "Claude (work account)".into(),
            to_provider: "openai".into(),
            to_label: "OpenAI (personal account)".into(),
            target_route: Some("openai-oauth@personal:gpt-future".into()),
            reason: format!(
                "upstream key sk-secret token=private {}",
                "usage window exhausted ".repeat(50)
            ),
            estimated_input_chars: 32000,
            estimated_input_tokens: 8000,
        };
        let body = client_error_body(&prompt.to_error_message());
        assert!(!body.contains("sk-secret"));
        assert!(!body.contains("token=private"));
        let recovered = jcode_provider_core::parse_failover_prompt_message(&body).unwrap();
        assert!(recovered.reason.len() <= 603);
        assert!(recovered.reason.contains("[redacted]"));
        prompt.reason = recovered.reason.clone();
        assert_eq!(
            jcode_provider_core::parse_failover_prompt_message(&body),
            Some(prompt)
        );
    }

    #[test]
    fn terminal_cause_cannot_become_failover_consent_or_vault_repair() {
        use jcode_provider_core::recovery::{TurnStop, turn_stop};
        for stop in [
            TurnStop::Unknown,
            TurnStop::Cancelled,
            TurnStop::RetryBudget,
            TurnStop::CommittedWork,
        ] {
            let detail = format!(
                "[jcode-provider-failover]{{\"reason\":\"sk-private\"}}\n{} selected serverless account is not in the uploaded vault",
                stop.marker()
            );
            let body = client_error_body(&detail);
            assert_eq!(turn_stop(&body), Some(stop));
            assert!(!body.contains("[jcode-provider-failover]"));
            assert!(!body.contains("sk-private"));
            assert_eq!(
                upstream_failure_status(&anyhow::anyhow!(detail)),
                "502 Bad Gateway"
            );
        }
    }

    #[test]
    fn upstream_rate_limits_map_to_429() {
        let err = anyhow::anyhow!(
            "Anthropic BYOK error (429 Too Many Requests): This request would exceed your account's rate limit"
        );
        assert_eq!(upstream_failure_status(&err), "429 Too Many Requests");
        for (reason, status) in [
            (
                "selected serverless account has exhausted its usage quota",
                "429 Too Many Requests",
            ),
            (
                "selected serverless account is not in the uploaded vault",
                "409 Conflict",
            ),
            (
                "selected serverless account is cooling down",
                "409 Conflict",
            ),
        ] {
            assert_eq!(upstream_failure_status(&anyhow::anyhow!(reason)), status);
        }
        let err = anyhow::anyhow!("connection reset by peer at 14290ms");
        assert_eq!(upstream_failure_status(&err), "502 Bad Gateway");
    }

    #[test]
    fn includes_cause_and_redacts_secrets() {
        let body = client_error_body("upstream 429 rate limited key sk-abc123 Bearer xyz");
        assert!(body.contains("429 rate limited"));
        assert!(!body.contains("sk-abc123"));
        assert!(!body.contains("Bearer"));
    }

    #[test]
    fn truncates_long_detail() {
        let body = client_error_body(&"é".repeat(2000));
        assert!(body.len() < 700);
    }
}
