//! Durable live-turn execution, crash recovery, and transcript persistence.

use super::continuity::Outcome;
use super::*;
use anyhow::{Context, bail};

mod guidance;
mod worker_rejection;
use guidance::{client_error_body, login_conflict};

#[cfg(test)]
#[path = "turns_tests.rs"]
mod tests;

#[derive(serde::Serialize, serde::Deserialize, Default)]
pub(super) struct StoredTranscript {
    pub(super) turns: Vec<StoredTurn>,
    // Written atomically with the last reply. Never infer identity from prompt text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) last_turn_id: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_response_usage: Option<ResponseUsage>,
    /// Exact final display snapshot for a direct mobile turn. Never restore access from this receipt.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "jcode_provider_core::deserialize_execution_environments"
    )]
    last_execution_environments: Option<Vec<jcode_provider_core::ExecutionEnvironment>>,
    /// Snapshot at this exact reply, not the cost of any later failed attempt.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "jcode_provider_core::deserialize_session_api_cost"
    )]
    pub(super) last_session_api_cost: Option<jcode_provider_core::SessionApiCost>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        with = "continuity::receipts"
    )]
    pub(super) native_commits: Vec<continuity::Commit>,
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

fn read_history(ctx: &TenantContext, session_id: &str) -> Result<Option<Vec<u8>>> {
    ctx.store()
        .read_optional(format!("sessions/{session_id}.json"))
        .context("read stored transcript")
}

fn decode_history(bytes: Option<&[u8]>) -> serde_json::Result<StoredTranscript> {
    let Some(bytes) = bytes else {
        return Ok(StoredTranscript::default());
    };
    let mut transcript: StoredTranscript = serde_json::from_slice(bytes)?;
    // The legacy session API also accepts arbitrary arrays. Only a
    // named, gateway-reserved field can ever carry a response receipt.
    if !bytes.trim_ascii_start().starts_with(b"{") {
        transcript.last_response_usage = None;
        transcript.last_execution_environments = None;
        transcript.last_session_api_cost = None;
        transcript.native_commits.clear();
    }
    Ok(transcript)
}

pub(super) fn load_transcript(ctx: &TenantContext, session_id: &str) -> Result<StoredTranscript> {
    decode_history(read_history(ctx, session_id)?.as_deref()).context("decode stored transcript")
}

const UPLOAD_CONFLICT: &str =
    "This session contains an uploaded file, not hosted chat history. Start a new session.";

/// Under the turn lease, distinguish a conflicting legacy upload from damage
/// to a hosted conversation. Never treat an unreadable file as empty history.
fn load_submission_history(
    ctx: &TenantContext,
    session_id: &str,
) -> std::result::Result<StoredTranscript, (&'static str, anyhow::Error)> {
    let internal = |error| ("500 Internal Server Error", error);
    let bytes = read_history(ctx, session_id).map_err(internal)?;
    match decode_history(bytes.as_deref()) {
        Err(error)
            if error.is_data()
                && bytes.as_deref().is_some_and(|bytes| {
                    session_file::is_unmanaged_document(ctx, session_id, bytes)
                }) =>
        {
            Err(("409 Conflict", anyhow::anyhow!(UPLOAD_CONFLICT)))
        }
        result => result.context("decode stored transcript").map_err(internal),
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
    receipts: response_usage::ReceiptHeaders,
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
    if let Some(active) = registry.live_progress(ctx.tenant_id().as_key(), session_id, turn_id) {
        return respond_pending(stream, &active, &receipts).await;
    }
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
    if let Some(model) = transcript
        .last_served_model
        .filter(|m| valid_served_model(m))
    {
        if receipts.serving_model {
            result["served_model"] = model.into();
        }
        if receipts.include_usage()
            && let Some(usage) = transcript.last_response_usage.filter(|u| !u.is_empty())
        {
            result["response_usage"] = serde_json::to_value(usage)?;
        }
    }
    if receipts.include_environments()
        && valid_mobile_id(session_id)
        && let Some(rows) = transcript.last_execution_environments
    {
        result["execution_environments"] = serde_json::json!(rows);
    }
    if receipts.include_session_api_cost()
        && let Some(cost) = transcript.last_session_api_cost
    {
        result["session_api_cost"] = serde_json::json!(cost);
    }
    result_response(stream, "200 OK", "", &serde_json::to_vec(&result)?).await
}

pub(super) async fn respond_pending(
    stream: &mut TcpStream,
    active: &cancellation::LiveProgress,
    receipts: &response_usage::ReceiptHeaders,
) -> Result<()> {
    let (progress, partial) = active.result_progress(receipts.after());
    respond_snapshot(stream, progress, partial, receipts).await
}

pub(super) async fn respond_snapshot(
    stream: &mut TcpStream,
    mut progress: LiveTurnProgress,
    partial: bool,
    receipts: &response_usage::ReceiptHeaders,
) -> Result<()> {
    let mut projection = String::new();
    if partial && let Some((events, text)) = receipts.after() {
        projection = format!("{PROGRESS_FROM_HEADER}: {events}:{text}\r\n");
    }
    if !receipts.serving_model {
        progress.served_model = None;
    }
    result_response(
        stream,
        "202 Accepted",
        &projection,
        &serde_json::to_vec(&progress)?,
    )
    .await
}

async fn result_response(
    stream: &mut TcpStream,
    status: &str,
    projection: &str,
    body: &[u8],
) -> Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nCache-Control: no-store\r\n{projection}Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body).await?;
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
fn seal_dispatch(ctx: &TenantContext, checkpoint: &TurnCheckpoint, outcome: Outcome) -> Result<()> {
    store_checkpoint(
        ctx,
        &TurnCheckpoint {
            pending_dispatch: None,
            grant_provider: None,
            pending_turn_id: None,
            in_flight: outcome == Outcome::Executing,
            continuity: continuity::Seal::new(checkpoint, outcome),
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
    submitted: Option<Vec<serde_json::Value>>,
) -> Result<(super::session_usage::CompletedTurn, Option<ResponseUsage>)> {
    validate_checkpoint(ctx, checkpoint)?;
    transcript.relay_history = checkpoint.context.as_ref().map(|context| {
        let mut history = submitted.unwrap_or_else(|| context.history.clone());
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
    continuity::record(
        &mut transcript,
        checkpoint,
        ctx.mobile_workspace(&checkpoint.session_id).is_some(),
    );
    transcript.last_turn_id = checkpoint.pending_turn_id.clone();
    if ctx.mobile_workspace(&checkpoint.session_id).is_none() {
        transcript.last_execution_environments = None;
    }
    transcript.last_served_account = result.served_account;
    transcript.last_served_model = result
        .usage
        .as_ref()
        .and_then(|usage| receipt_model(&checkpoint.provider, &usage.model))
        .map(str::to_owned);
    // Replace or clear the counters in the same write as the identity and
    // reply. A later exact lookup can opt in independently of the POST.
    transcript.last_response_usage = result
        .usage
        .as_ref()
        .and_then(|usage| usage.response_usage)
        .filter(|usage| {
            transcript
                .last_turn_id
                .as_deref()
                .is_some_and(valid_session_id)
                && transcript.last_served_model.is_some()
                && !usage.is_empty()
        });
    transcript.context = result.context;
    transcript.turns.push(StoredTurn {
        prompt: checkpoint.prompt.clone(),
        response: result.response,
    });
    let rel = format!("sessions/{}.json", checkpoint.session_id);
    ctx.store()
        .replace_scoped(rel, &serde_json::to_vec(&transcript)?)
        .context("persist turn transcript")?;
    seal_dispatch(ctx, checkpoint, Outcome::Committed)?;
    let turn = super::session_usage::CompletedTurn {
        tenant: ctx.tenant_id().as_key().to_owned(),
        session: checkpoint.session_id.clone(),
        provider: checkpoint.provider.clone(),
        count: transcript.turns.len(),
        usage: result.usage,
    };
    Ok((turn, transcript.last_response_usage))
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
) -> Result<()> {
    validate_checkpoint(&ctx, &checkpoint)?;
    anyhow::ensure!(checkpoint.can_dispatch(), "checkpoint not safe to dispatch");
    let lease =
        handoff::Lease::acquire(&ctx, &checkpoint.session_id)?.context("session already owned")?;
    let turn = resume_under_lease(ctx, checkpoint, executor, admission, metrics, &lease).await?;
    // Do not hand a stale, unlocked read-modify-write back to the boot task.
    let mut m = metrics.lock().unwrap_or_else(|e| e.into_inner());
    m.session_usage.refresh(&turn.tenant, &turn.session);
    m.session_usage.record(turn);
    Ok(())
}

async fn resume_under_lease(
    mut ctx: TenantContext,
    checkpoint: TurnCheckpoint,
    executor: &TurnExecutor,
    admission: Option<&TurnAdmission>,
    metrics: &StdMutex<GatewayMetrics>,
    lease: &handoff::Lease,
) -> Result<super::session_usage::CompletedTurn> {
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
            && saved.provider == checkpoint.provider
            && saved.grant_provider == checkpoint.grant_provider,
        "stale checkpoint"
    );
    let checkpoint = saved;
    ctx.grant_provider.clone_from(&checkpoint.grant_provider);
    let token = cancellation_token(checkpoint.pending_turn_id.as_deref());
    let mut request = TurnRequest {
        plan_title: None,
        context: checkpoint.context.clone(),
        prompt: checkpoint.prompt.clone(),
        provider: checkpoint.provider.clone(),
    };
    if let Err(warning) = request.guard_chat_keys() {
        seal_dispatch(&ctx, &checkpoint, Outcome::Failed)?;
        bail!(warning);
    }
    lease.admit(token, None).await?;
    let mut transcript = load_transcript(&ctx, &checkpoint.session_id)?;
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
    if let Some(ms) = checkpoint.started_at_ms(token) {
        let _ = active.progress.started_at_ms.set(ms);
    }
    active
        .progress
        .begin_session_cost(&ctx, &checkpoint, &transcript, false);
    let result = tokio::select! {
        biased;
        _ = active.signal.wait_for(|cancelled| *cancelled) => Err(anyhow::anyhow!("turn explicitly cancelled")),
        result = async {
            let _guard = match admission {
                Some(acquire) => Some(acquire(ctx.clone(), checkpoint.session_id.clone()).await?),
                None => None,
            };
            seal_dispatch(&ctx, &checkpoint, Outcome::Executing)?;
            super::usage::meter(&ctx, super::cancellation::with_live_progress(active.progress.clone(), async {
                metrics.lock().unwrap_or_else(|e| e.into_inner()).resumed_on_boot += 1;
                executor(ctx.clone(), checkpoint.session_id.clone(), request).await
            })).await
        } => result,
    }.map_err(|error| active.progress.preserve_failure(error));
    {
        let mut m = metrics.lock().unwrap_or_else(|e| e.into_inner());
        m.active_turns = m.active_turns.saturating_sub(1);
        m.turn_finished(&checkpoint.tenant_id, &checkpoint.session_id, now_unix_s());
        m.failed_turns += u64::from(result.is_err());
    }
    if let Err(error) = &result {
        active
            .progress
            .save_session_cost(&ctx, &checkpoint.session_id, false, false);
        seal_dispatch(&ctx, &checkpoint, Outcome::failure(error))?;
    }
    let result = result.context("resume checkpoint execution")?;
    transcript.last_session_api_cost = active.progress.snapshot().session_api_cost;
    let outcome = store_result(&ctx, &checkpoint, transcript, result, None);
    active
        .progress
        .save_session_cost(&ctx, &checkpoint.session_id, outcome.is_ok(), false);
    outcome.map(|(turn, _)| turn)
}

async fn execute_turn(
    ctx: &TenantContext,
    session_id: &str,
    req: &TurnRequest,
    executor: Option<TurnExecutor>,
) -> Result<TurnResult> {
    if let Some(executor) = executor {
        if let Some(progress) = cancellation::current_progress() {
            progress
                .bash_scope
                .get_or_init(|| ctx.execution_scope(session_id));
        }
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
        grant.current()?.expose(),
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
    ctx: &'a TenantContext,
    session: &'a str,
    metrics: &'a StdMutex<GatewayMetrics>,
    lease: Option<&'a handoff::Lease>,
}
impl<'a> TurnErrorSink<'a> {
    pub(super) fn new(
        ctx: &'a TenantContext,
        session: &'a str,
        metrics: &'a StdMutex<GatewayMetrics>,
    ) -> Self {
        Self {
            ctx,
            session,
            metrics,
            lease: None,
        }
    }

    fn under_lease(self, lease: &'a handoff::Lease) -> Self {
        self.metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .session_usage
            .refresh(self.ctx.tenant_id().as_key(), self.session);
        Self {
            lease: Some(lease),
            ..self
        }
    }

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
        let tenant = self.ctx.tenant_id().as_key();
        let mut m = self.metrics.lock().unwrap_or_else(|e| e.into_inner());
        // A validation or rate-limit rejection can arrive at a different
        // gateway during a live turn. Never overwrite its owner's record or
        // allocate a lock file for an arbitrary rejected session ID.
        let _temporary = if self.lease.is_none() {
            if !m.session_usage.tracked(tenant, self.session) {
                return;
            }
            let Ok(Some(lease)) = handoff::Lease::acquire(self.ctx, self.session) else {
                return;
            };
            m.session_usage.refresh(tenant, self.session);
            Some(lease)
        } else {
            None
        };
        m.session_usage
            .served_error(tenant, self.session, status, summary);
    }
}

/// Header-only authority for a new native submission, never part of a TurnRequest.
pub(super) struct SandboxAuth<'a> {
    pub(super) account: &'a Arc<SecretString>,
    pub(super) verify: AccountVerifier,
    pub(super) grant_provider: &'a str,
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
    include_response_usage: bool,
    migration: handoff::Headers,
    sandbox: Option<SandboxAuth<'_>>,
    metrics: Arc<StdMutex<GatewayMetrics>>,
) -> Result<()> {
    let errors = TurnErrorSink::new(ctx, session_id, &metrics);
    let Ok(mut req) = serde_json::from_slice::<TurnRequest>(body) else {
        return errors
            .plain(stream, "400 Bad Request", "invalid turn json")
            .await;
    };
    if migration.requires_tool_scope && req.tool_scope().is_none() {
        return errors
            .plain(stream, "400 Bad Request", "missing tool scope")
            .await;
    }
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
    // Authenticate after local validation but before superseding any active
    // turn, acquiring a lease, committing SSE, or writing a checkpoint.
    let mut authorized;
    let ctx = if let Some(auth) = sandbox {
        if !turn_id.is_some_and(|id| id.len() == 36 && uuid::Uuid::parse_str(id).is_ok()) {
            return errors
                .plain(stream, "400 Bad Request", "invalid turn id")
                .await;
        }
        if !matches!(auth.grant_provider, "openai" | "anthropic")
            || req.provider != auth.grant_provider
            || req.context.as_ref().is_some_and(|c| {
                c.inference_binding.is_some() || c.worker_owns_loop || c.worker_handles_tools
            })
        {
            return errors
                .plain(stream, "403 Forbidden", "hosted provider required")
                .await;
        }
        if (auth.verify)(auth.account.expose().to_owned())
            .await
            .ok()
            .as_ref()
            != Some(ctx.tenant_id())
        {
            return errors
                .plain(stream, "403 Forbidden", "cloud account mismatch")
                .await;
        }
        authorized = ctx.clone();
        authorized.sandbox = Some(MobileWorkspace::native(
            ctx,
            session_id,
            auth.account,
            migration.grant_expires,
        ));
        &authorized
    } else {
        ctx
    };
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
    let supersede_stale = supersede_stale.filter(|id| {
        migration.expected_revision.is_none()
            && !token.is_empty()
            && *id != token
            && continuity::uuid(id)
    });
    // A handoff continues the original clock, never the new executor's leg.
    let submitted_at_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .filter(|ms| *ms > 0);
    let registered = if let Some(previous) = supersede_stale {
        if !continuity::can_supersede(ctx, session_id, token) {
            return errors
                .plain(
                    stream,
                    "409 Conflict",
                    "session revision changed; reopen to sync the original chat",
                )
                .await;
        }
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
    // The other generation may have recorded the initial submission after
    // we started. Refresh before even a rejected receipt can write an error.
    let errors = errors.under_lease(&lease);
    let resume = migration.resume.as_deref().map(|token| handoff::Resume {
        token,
        body,
        scope: req.tool_scope(),
        grant_provider: ctx.grant_provider.as_deref(),
    });
    // Check even if the last turn failed and has no transcript row. Read
    // before consuming a handoff so a storage error cannot burn its proof.
    let Ok((previous, recent_attempt_ids)) =
        continuity::prepare_attempt(ctx, session_id, token, resume.is_some())
    else {
        return errors
            .plain(
                stream,
                "409 Conflict",
                "session revision changed; reopen to sync the original chat",
            )
            .await;
    };
    let Ok(resumed) = lease.admit(token, resume).await else {
        return errors
            .plain(stream, "409 Conflict", "invalid or unavailable handoff")
            .await;
    };
    // An older receipt proves no original scope. Keep the fixed transport,
    // but never enable renewal from the resume header, even on a later yield.
    let mut legacy;
    let ctx = if resumed.as_ref().is_some_and(|p| p.grant_provider.is_none()) {
        legacy = ctx.clone();
        legacy.grant_provider = None;
        &legacy
    } else {
        ctx
    };
    let (mut req, resumed, prior_usage, original_history, claimed) = match resumed {
        // admit verified the resume body against the original submission,
        // even if the draining executor expanded its private conversation.
        Some(saved) => (
            saved.request,
            Some(saved.state),
            saved.usage,
            req.context.map(|c| c.history),
            saved.claimed,
        ),
        None => (req, None, None, None, HashSet::new()),
    };
    let started_at_ms = if resumed.is_some() {
        previous.as_ref().and_then(|cp| cp.started_at_ms(token))
    } else {
        submitted_at_ms.filter(|_| !token.is_empty())
    };
    if let Some(ms) = started_at_ms {
        let _ = active.progress.started_at_ms.set(ms);
    }
    let native_phone = ctx
        .mobile_workspace(session_id)
        .is_some_and(|w| w.continuation_revision().is_some());
    let direct = ctx
        .mobile_workspace(session_id)
        .and_then(MobileWorkspace::handoff)
        .is_some();
    // Read and compare under the existing cross-generation lease *before*
    // SSE acceptance, accounting, or replacing the last durable checkpoint.
    let (prepared, submitted) = if resumed.is_none()
        && (continuity::native_id(session_id) || migration.expected_revision.is_some())
    {
        if supersede_stale.is_some()
            && previous
                .as_ref()
                .is_some_and(continuity::unresolved_attempt)
        {
            let marker = jcode_provider_core::recovery::HOSTED_UNKNOWN;
            return errors.plain(stream, "409 Conflict", &format!(
                "{marker} The previous turn could not be verified. Reopen the original chat and check the workspace before continuing."
            )).await;
        }
        let mut saved = match load_submission_history(ctx, session_id) {
            Ok(saved) => saved,
            Err((status, _)) => {
                let message = if status == "409 Conflict" {
                    UPLOAD_CONFLICT
                } else {
                    "session history unavailable"
                };
                return errors.plain(stream, status, message).await;
            }
        };
        let Ok(submitted) = continuity::admit(
            ctx,
            session_id,
            token,
            migration.expected_revision.as_deref(),
            previous,
            &mut saved,
            &mut req,
        ) else {
            return errors
                .plain(
                    stream,
                    "409 Conflict",
                    "session revision changed; reopen to sync the original chat",
                )
                .await;
        };
        (Some(saved), submitted)
    } else {
        drop(previous);
        (None, original_history)
    };
    if worker::routable(ctx, session_id, token) {
        worker::pin(ctx, session_id, &req, &active.progress, &metrics);
    }
    let outgoing = Arc::new(StdMutex::new(None));
    // Only a native relay with the live SSE control channel can repair this
    // login. Never ask a standalone, worker-inference or polling client.
    if stream_events
        && recovery_events
        && migration.enabled
        && matches!(req.provider.as_str(), "anthropic" | "openai")
        && let Some(context) = &req.context
        && context.inference_binding.is_none()
        && let Some(method) = context.route.as_ref().and_then(|r| r.api_method.as_deref())
        && jcode_provider_core::oauth_account_label(method).is_some()
        && let Some(key) = jcode_provider_core::route_pool_key(method)
    {
        let _ = active.progress.renewal_account.set(key);
    }
    if resumed.is_some() {
        active.progress.snapshot().committed = true;
    }
    // Only migrate work that predates cutover. A fresh turn or resume that
    // reached an already draining fallback could otherwise migrate to itself
    // after every tool round, with no healthy successor to take over.
    let workspace = migration.workspace && ctx.sandbox_workspace(session_id).is_some();
    let (drain, grant_expires) = {
        let metrics = metrics.lock().unwrap_or_else(|e| e.into_inner());
        let can_migrate = migration.enabled
            && !token.is_empty()
            && !metrics.draining.load(std::sync::atomic::Ordering::Acquire);
        let expires = can_migrate.then_some(migration.grant_expires);
        metrics.track_runtime(
            &active.progress,
            migration.protocol,
            expires,
            workspace.then_some(direct),
        );
        (metrics.draining.clone(), expires)
    };
    let boundary = handoff::Boundary {
        mobile: direct,
        drain,
        progress: Arc::clone(&active.progress),
        grant_expires,
        resumed: resumed.into(),
        claimed: claimed.into(),
        workspace,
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
    let mut checkpoint = TurnCheckpoint {
        tenant_id: ctx.tenant_id().as_key().to_string(),
        session_id: session_id.to_string(),
        context: req.context.clone(),
        prompt: req.prompt.clone(),
        provider: req.provider.clone(),
        // A resumed native turn is still unfinished for observers while its
        // exclusive lease is held. It can never boot-dispatch: the original
        // prompt gets neither a queue identity nor a grant on a resume.
        in_flight: migration.resume.is_none()
            || ((direct || continuity::native_id(session_id)) && continuity::uuid(token)),
        turn_clock: started_at_ms.map(|ms| (token.to_owned(), ms)),
        pending_turn_id: turn_id.map(str::to_owned),
        continuity: None,
        grant_provider: ctx.grant_provider.clone(),
        pending_dispatch: (migration.resume.is_none()
            && req.provider != "worker"
            // Older gateways recover using only request.provider. Never queue
            // a mismatched scope, even if this generation could preserve it.
            && ctx.grant_provider.as_deref() == Some(req.provider.as_str())
            // A rollback may boot a gateway that ignores tool_scope. It must
            // not pick up a restricted turn that was waiting for admission.
            && req.tool_scope().is_none()
            // Boot cannot restore a live, account-bound workspace, and must
            // not replay a sandbox-capable turn against a device instead.
            && ctx.sandbox_workspace(session_id).is_none()
            // A restored computer turn has two different history prefixes.
            // Boot does not have the verified original request to recover it.
            && submitted.is_none()
            && admission.is_some())
        .then(|| uuid::Uuid::new_v4().to_string()),
        updated_at_unix_s: now_unix_s(),
        recent_attempt_ids,
    };
    if !checkpoint.can_dispatch() {
        checkpoint.grant_provider = None;
    }
    if native_phone {
        // Never acknowledge a phone prompt before its identity is on disk.
        // No handoff or boot redispatch is permitted. Like a native SSE loss,
        // losing the acceptance reply must NOT cancel or repeat the work.
        if store_checkpoint(ctx, &checkpoint).is_err() {
            return errors
                .plain(
                    stream,
                    "500 Internal Server Error",
                    "unable to record phone turn",
                )
                .await;
        }
        let ack = serde_json::to_vec(&serde_json::json!({
            "session_id":session_id, "tenant_id":tenant_key, "turn_id":token,
        }))?;
        let _ = tokio::time::timeout(Duration::from_secs(3), async {
            respond(stream, "202 Accepted", "application/json", &ack).await?;
            stream.shutdown().await?;
            Ok::<_, anyhow::Error>(())
        })
        .await;
    }
    let started = Instant::now();
    // The 1.11.7 desktop recognizes the original cooldown reason as a
    // terminal account choice. With newer guidance it can resend automatic
    // continuations. Use only the actual header, never a version in a prompt.
    // This selects wording, not admission, routing, or the outcome.
    let legacy_native = client_version.is_some_and(|v| v.split('+').next() == Some("1.11.7"))
        && migration.enabled
        && migration.resume.is_none()
        && recovery_events
        && matches!(req.provider.as_str(), "anthropic" | "openai")
        && req
            .context
            .as_ref()
            .is_some_and(|c| c.inference_binding.is_none());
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
    // Return precisely the receipt written to disk even if a background tool
    // changes state between storing the turn and flushing the terminal frame.
    let mut final_environments = None;
    let mut final_cost = None;
    let outcome_future = async {
        let mut transcript = match prepared {
            Some(saved) => saved,
            None if migration.resume.is_none() => load_submission_history(ctx, session_id)?,
            None => load_transcript(ctx, session_id)
                .map_err(|error| ("500 Internal Server Error", error))?,
        };
        active.progress.begin_session_cost(
            ctx,
            &checkpoint,
            &transcript,
            migration.resume.is_some(),
        );
        // A phone never sends prior messages or a system prompt. Read the latest
        // committed history *under the turn lease* rather than at attach time.
        // Never inherit an older relay's worker binding, route or system policy.
        if !native_phone && migration.resume.is_none() && ctx.mobile_workspace(session_id).is_some()
        {
            let context = req
                .context
                .as_mut()
                .context("missing mobile context")
                .map_err(|error| ("400 Bad Request", error))?;
            context.history = match transcript.context.take() {
                Some(saved) => saved.history,
                None => transcript.turns.iter().flat_map(|turn| [
                    serde_json::json!({"role":"user","content":[{"type":"text","text":turn.prompt}]}),
                    serde_json::json!({"role":"assistant","content":[{"type":"text","text":turn.response}]}),
                ]).collect(),
            };
            checkpoint.context.clone_from(&req.context);
        }
        if !native_phone {
            store_checkpoint(ctx, &checkpoint)
                .map_err(|error| ("500 Internal Server Error", error))?;
        }
        let mut result = tokio::select! {
            biased;
            _ = active.signal.wait_for(|cancelled| *cancelled) => {
                // Do not recover an explicitly stopped turn after a restart.
                let error = active.progress.preserve_failure(anyhow::anyhow!("turn explicitly cancelled"));
                seal_dispatch(ctx, &checkpoint, Outcome::failure(&error)).map_err(|error| ("500 Internal Server Error", error))?;
                return Err(("409 Conflict", error));
            }
            result = async {
                // Waiting for a draining generation is cancellable and not billable.
                let _guard = match admission {
                    Some(acquire) => Some(acquire(ctx.clone(), session_id.to_owned()).await?),
                    None => None,
                };
                if checkpoint.pending_dispatch.is_some() {
                    seal_dispatch(ctx, &checkpoint, Outcome::Executing)?;
                }
                // Close the record writer before releasing this exact turn lease,
                // even if Stop or usage expiry drops the executor and its forks.
                let _inference = if req.provider == "worker" {
                    super::inference_log::attach(ctx, session_id, token, &active.progress)
                } else { None };
                super::usage::meter(ctx, super::cancellation::with_live_progress(
                    Arc::clone(&active.progress),
                    boundary.run(execute_turn(ctx, session_id, &req, executor)),
                )).await
            } => {
                // A returned failure is terminal, not an interrupted process.
                // Boot recovery must not re-run the original prompt, even when
                // this client used a non-streaming submission.
                let result = result.map_err(|error| active.progress.preserve_failure(error));
                if let Err(error) = &result {
                    seal_dispatch(ctx, &checkpoint, Outcome::failure(error)).map_err(|error| ("500 Internal Server Error", error))?;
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
            // Direct messages never have a boot dispatch. Keep the original
            // active clock through handoff, not a synthetic failure receipt.
            if !direct {
                seal_dispatch(ctx, &checkpoint, Outcome::Failed)
                    .map_err(|e| ("500 Internal Server Error", e))?;
            }
            let reverify = state.workspace_until.is_some();
            receipt = Some((
                reverify,
                lease
                    .publish(
                        token,
                        &req,
                        body,
                        ctx.grant_provider.as_deref(),
                        state,
                        result.usage,
                    )
                    .await
                    .map_err(|e| ("500 Internal Server Error", e))?,
            ));
            return Ok((String::new(), 0, None, None, None));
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
        if let Some(workspace) = ctx.mobile_workspace(session_id) {
            final_environments =
                EnvironmentActivity::capture_receipt(workspace.session(), &active.progress);
            transcript
                .last_execution_environments
                .clone_from(&final_environments);
        }
        final_cost = active.progress.snapshot().session_api_cost;
        transcript.last_session_api_cost = final_cost;
        let (turn, response_usage) = store_result(ctx, &checkpoint, transcript, result, submitted)
            .map_err(|error| ("500 Internal Server Error", error))?;
        let count = turn.count;
        metrics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .session_usage
            .record(turn);
        Ok((
            response,
            count,
            served_account,
            served_usage,
            response_usage,
        ))
    };
    #[cfg(target_os = "linux")]
    let outcome_future = worker::owner::drive(
        ctx,
        session_id,
        token,
        &active.progress,
        &metrics,
        outcome_future,
    );
    let outcome: std::result::Result<_, (&str, anyhow::Error)> = match events.as_mut() {
        Some(emitter) => emitter.drive(stream, outcome_future).await,
        None => outcome_future.await,
    };
    active.progress.save_session_cost(
        ctx,
        session_id,
        outcome.is_ok() && receipt.is_none(),
        receipt.is_some(),
    );
    if let Some((reverify, token)) = receipt {
        {
            let mut m = metrics.lock().unwrap_or_else(|e| e.into_inner());
            m.active_turns = m.active_turns.saturating_sub(1);
            m.turn_finished(ctx.tenant_id().as_key(), session_id, now_unix_s());
        }
        drop(active);
        drop(lease);
        let body = if direct {
            serde_json::json!({"mobile_handoff":token})
        } else if reverify {
            serde_json::json!({"handoff":token,"reverify_workspace":true})
        } else {
            serde_json::json!({"handoff":token})
        }
        .to_string();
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
            Ok((_, _, account, usage, _)) => (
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
            Ok((_, count, ..)) => (String::new(), Some(*count as u64)),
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
    if native_phone {
        if let Err((status, error)) = outcome {
            errors.record(status, &client_error_body(&format!("{error:#}")));
        }
        // The viewer polls only the exact durable identity, never a second POST.
        return Ok(());
    }
    match outcome {
        Ok((response, turn_count, served_account, usage, response_usage)) => {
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
            if include_response_usage && let Some(usage) = response_usage {
                out["response_usage"] = serde_json::to_value(usage)?;
            }
            if let Some(rows) = final_environments {
                out["execution_environments"] = serde_json::json!(rows);
            }
            if let Some(cost) = final_cost {
                out["session_api_cost"] = serde_json::json!(cost);
            }
            let out = out.to_string();
            if let Some(emitter) = events.as_mut() {
                return emitter.finish(stream, "200 OK", &out).await;
            }
            respond(stream, "200 OK", "application/json", out.as_bytes()).await
        }
        Err((status, error)) => {
            // turn_log already sent the bounded client error to the journal.
            // Do not log the unfiltered provider payload a second time.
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
            let detail = format!("{error:#}");
            let body = client_error_body(&detail);
            let prompt = jcode_provider_core::parse_failover_prompt_message(&body);
            let summary = prompt
                .as_ref()
                .map(|p| p.reason.as_str())
                .unwrap_or_else(|| {
                    body.strip_prefix("turn execution or persistence failed: ")
                        .unwrap_or(&body)
                });
            // Match the whole unwrapped precondition. In particular, never
            // replace a committed or uncertain receipt, even on a 409. Keep
            // the canonical guidance in the journal and operator dashboard.
            let wire = if legacy_native
                && status == "409 Conflict"
                && detail == VaultRouteError::CoolingDown.message()
            {
                "turn execution or persistence failed: selected serverless account is cooling down"
            } else {
                &body
            };
            if let Some(emitter) = events.as_mut() {
                errors.record(status, summary);
                return emitter.finish(stream, status, wire).await;
            }
            errors
                .send(stream, status, "text/plain", wire.as_bytes(), summary)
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
    ExactManifestMissing,
    RenewalUnavailable,
    Exhausted,
    CoolingDown,
    PoolUnavailable,
    RevisionChanged,
}

impl VaultRouteError {
    fn message(self) -> &'static str {
        match self {
            Self::Missing => "selected serverless account is not in the uploaded vault",
            Self::ExactManifestMissing => {
                "Jcode can't select a login for this model yet. Check /login on your device and sync your serverless accounts."
            }
            Self::RenewalUnavailable => {
                "Jcode could not refresh the selected serverless login. Check /login or choose another account with /model."
            }
            Self::Exhausted => "selected serverless account has exhausted its usage quota",
            Self::CoolingDown => "selected serverless account is cooling down",
            Self::PoolUnavailable => "no BYOK pool account currently available",
            Self::RevisionChanged => "AuthProxy routing revision changed during account selection",
        }
    }

    fn from_detail(detail: &str) -> Option<Self> {
        // Match the entire chain, never a provider's quote or an outer context.
        [
            Self::Missing,
            Self::ExactManifestMissing,
            Self::RenewalUnavailable,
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

/// A released worker can JSON-escape the stop marker. Only decode the same
/// envelopes and diagnostic fields that will actually be classified on the wire.
pub(super) fn escaped_worker_loss(detail: &str) -> bool {
    detail.contains('\\')
        && worker_rejection::classify(detail)
            .is_some_and(|(_, reason)| reason == jcode_provider_core::recovery::HOSTED_UNKNOWN)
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
    let detail = format!("{error:#}");
    if let Some((status, reason)) = worker_rejection::classify(&detail) {
        // This is a diagnostic, never permission to repeat the whole turn.
        let error = anyhow::Error::msg(reason);
        return if committed {
            (
                "409 Conflict",
                error.context(HOSTED_NO_REPLAY.trim_end_matches(':')),
            )
        } else {
            (status, error)
        };
    }
    if committed {
        // A 429 here could trigger a whole-turn retry on an older client. Keep
        // the stop marker AND distinguish a local conflict from a broken gateway.
        // A provider can also report a definitive plan reset between two
        // rounds, before the vault has recorded the depleted account. A
        // generic 429, transport error or uncertain outcome is not proof.
        let status = if VaultRouteError::from_detail(&detail).is_some()
            || guidance::worker_binding_conflict(&detail)
            || jcode_provider_core::is_definitive_usage_exhaustion(&detail)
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
    let raw = format!("{error:#}");
    let detail = raw.to_ascii_lowercase();
    if jcode_provider_core::recovery::turn_stop_lowercase(&detail).is_some() {
        return "502 Bad Gateway";
    }
    if let Some((status, _)) = worker_rejection::fallback(&raw) {
        return status;
    }
    if error.to_string() == jcode_provider_core::models::ChatGptModelUnavailable.to_string() {
        return "400 Bad Request";
    }
    if jcode_provider_core::parse_failover_prompt_message(&error.to_string()).is_some() {
        return "409 Conflict";
    }
    if let Some(route) = VaultRouteError::from_detail(&raw) {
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

#[cfg(test)]
mod client_error_body_tests;
