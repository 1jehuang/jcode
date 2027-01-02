//! Durable turn checkpoints, exact result reattachment, and leased boot recovery.

use super::*;

/// Read-only reattachment after a broken stream. Never return a continuation
/// token, start an executor, or substitute another turn's last response.
pub(in crate::gateway) async fn handle_result(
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

pub(in crate::gateway) async fn respond_pending(
    stream: &mut TcpStream,
    active: &cancellation::LiveProgress,
    receipts: &response_usage::ReceiptHeaders,
) -> Result<()> {
    let (progress, partial) = active.result_progress(receipts.after());
    respond_snapshot(stream, progress, partial, receipts).await
}

pub(in crate::gateway) async fn respond_snapshot(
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

pub(super) fn store_checkpoint(ctx: &TenantContext, checkpoint: &TurnCheckpoint) -> Result<()> {
    validate_checkpoint(ctx, checkpoint)?;
    let rel = format!("sessions/{}.checkpoint.json", checkpoint.session_id);
    ctx.store()
        .replace_scoped(rel, &serde_json::to_vec(checkpoint)?)
        .context("persist turn checkpoint")?;
    Ok(())
}

/// A tool can have external effects before the first live event. Consume the
/// queue identity under the session lease, not in the asynchronous event sink.
pub(super) fn seal_dispatch(
    ctx: &TenantContext,
    checkpoint: &TurnCheckpoint,
    outcome: Outcome,
) -> Result<()> {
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

pub(super) fn store_result(
    ctx: &TenantContext,
    checkpoint: &TurnCheckpoint,
    mut transcript: StoredTranscript,
    result: TurnResult,
    submitted: Option<Vec<serde_json::Value>>,
) -> Result<(session_usage::CompletedTurn, Option<ResponseUsage>)> {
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
    let turn = session_usage::CompletedTurn {
        tenant: ctx.tenant_id().as_key().to_owned(),
        session: checkpoint.session_id.clone(),
        provider: checkpoint.provider.clone(),
        count: transcript.turns.len(),
        usage: result.usage,
    };
    Ok((turn, transcript.last_response_usage))
}

/// Turns submitted without an ID must use the same registry key after recovery.
pub(super) fn cancellation_token(turn_id: Option<&str>) -> &str {
    turn_id.unwrap_or("")
}

pub(in crate::gateway) async fn resume_checkpoint(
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
) -> Result<session_usage::CompletedTurn> {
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
        active.progress.started_at_ms.get_or_init(|| ms);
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
            usage::meter(&ctx, cancellation::with_live_progress(active.progress.clone(), async {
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
