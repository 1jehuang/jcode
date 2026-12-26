//! Persistence failures must not erase transcripts, lose checkpoints, or leak active counts.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[path = "turns/worker_rejection_tests.rs"]
mod worker_rejection_tests;

fn context(root: &std::path::Path) -> TenantContext {
    let mut ctx = TenantContext::remote(
        TenantId::remote("test-tenant").unwrap(),
        root,
        "http://127.0.0.1:1",
        SecretString::new("test-grant"),
    )
    .unwrap();
    ctx.grant_provider = Some("anthropic".into());
    ctx
}

fn recovery_metrics(root: &std::path::Path) -> StdMutex<GatewayMetrics> {
    StdMutex::new(GatewayMetrics::new("http://unused".into(), root.to_owned()))
}

#[tokio::test]
async fn boot_never_dispatches_a_legacy_credential_paste() {
    let root = tempfile::tempdir().unwrap();
    let ctx = context(root.path());
    let mut cp = checkpoint();
    cp.prompt = "hf_0123456789abcdefghijklmnop".into();
    store_checkpoint(&ctx, &cp).unwrap();
    let metrics = recovery_metrics(root.path());
    let calls = Arc::new(AtomicUsize::new(0));
    let executor = successful_executor(calls.clone());
    let error = resume_checkpoint(ctx, cp, &executor, None, &metrics)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("/login key"));
    assert!(!error.to_string().contains("hf_"));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(scan_inflight_checkpoints(root.path()).is_empty());
}

#[tokio::test]
async fn boot_honors_stop_for_the_original_turn_before_admission() {
    let root = tempfile::tempdir().unwrap();
    let ctx = context(root.path());
    let cp = checkpoint();
    store_checkpoint(&ctx, &cp).unwrap();
    let metrics = recovery_metrics(root.path());
    let registry = metrics.lock().unwrap().cancellations.clone();
    registry
        .cancel("test-tenant", "session", "original-turn")
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let admission: TurnAdmission = Arc::new(|_, _| panic!("cancelled before admission"));
    let executor = successful_executor(calls.clone());
    let error = resume_checkpoint(ctx, cp, &executor, Some(&admission), &metrics)
        .await
        .unwrap_err();
    assert!(format!("{error:#}").contains("cancelled"));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(registry.working_sessions().is_empty());
    assert_eq!(metrics.lock().unwrap().active_turns, 0);
    assert!(scan_inflight_checkpoints(root.path()).is_empty());
}

#[tokio::test]
async fn recovery_stop_during_cleanup_cannot_erase_a_lost_receipt() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ctx = context(root.path());
    let mut cp = checkpoint();
    cp.session_id = "session_recovery".into();
    let id = uuid::Uuid::new_v4().to_string();
    cp.pending_turn_id = Some(id.clone());
    store_checkpoint(&ctx, &cp)?;
    let metrics = recovery_metrics(root.path());
    let registry = metrics.lock().unwrap().cancellations.clone();
    let executor: TurnExecutor = Arc::new(move |ctx, session, _| {
        let (registry, id) = (registry.clone(), id.clone());
        Box::pin(async move {
            LiveTurnProgress::failure_reporter().unwrap()(&anyhow::anyhow!(
                "hosted turn outcome unknown: lost reply"
            ));
            registry.cancel(ctx.tenant_id().as_key(), &session, &id)?;
            std::future::pending().await
        })
    });
    let error = tokio::time::timeout(
        Duration::from_secs(3),
        resume_checkpoint(ctx.clone(), cp, &executor, None, &metrics),
    )
    .await?
    .unwrap_err();
    assert_eq!(Outcome::failure(&error), Outcome::UnknownOutcome);
    assert!(scan_inflight_checkpoints(root.path()).is_empty());
    let saved: serde_json::Value = serde_json::from_slice(
        &ctx.store()
            .read_scoped("sessions/session_recovery.checkpoint.json")?,
    )?;
    assert_eq!(saved["continuity"]["outcome"], "unknown_outcome");
    assert_eq!(metrics.lock().unwrap().active_turns, 0);
    Ok(())
}

#[test]
fn clock_requires_the_original_turn_identity() {
    let mut cp = checkpoint();
    assert_eq!(cp.started_at_ms("original-turn"), None);
    cp.turn_clock = Some(("original-turn".into(), 123));
    assert_eq!(cp.started_at_ms("other-turn"), None);
    assert_eq!(cp.started_at_ms("original-turn"), Some(123));
}

fn checkpoint() -> TurnCheckpoint {
    TurnCheckpoint {
        context: None,
        tenant_id: "test-tenant".into(),
        session_id: "session".into(),
        prompt: "retry this turn".into(),
        provider: "anthropic".into(),
        in_flight: true,
        turn_clock: None,
        pending_turn_id: Some("original-turn".into()),
        pending_dispatch: Some(uuid::Uuid::new_v4().to_string()),
        grant_provider: Some("anthropic".into()),
        continuity: None,
        updated_at_unix_s: 1,
        recent_attempt_ids: vec![],
    }
}

fn successful_executor(calls: Arc<AtomicUsize>) -> TurnExecutor {
    Arc::new(move |_, _, _| {
        calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            Ok(TurnResult {
                usage: None,
                served_account: None,
                context: None,
                response: "answer".into(),
            })
        })
    })
}

#[test]
fn transcript_loading_only_defaults_when_the_file_is_missing() {
    let root = tempfile::tempdir().unwrap();
    let ctx = context(root.path());
    assert!(load_transcript(&ctx, "session").unwrap().turns.is_empty());
    ctx.store()
        .write_scoped("sessions/session.json", b"not json")
        .unwrap();
    assert!(load_transcript(&ctx, "session").is_err());
    std::fs::remove_file(ctx.store().resolve("sessions/session.json").unwrap()).unwrap();
    std::fs::create_dir(ctx.store().resolve("sessions/session.json").unwrap()).unwrap();
    assert!(load_transcript(&ctx, "session").is_err());
}

#[test]
fn upload_conflict_never_masks_storage_or_managed_transcript_damage() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ctx = context(root.path());
    let internal = |id| {
        let (status, error) = load_submission_history(&ctx, id).err().unwrap();
        assert_eq!(status, "500 Internal Server Error", "{error}");
    };
    for bytes in [
        "{",
        "{} trailing",
        r#"{"t\u0075rns":[{"prompt":"incomplete"}]}"#,
        r#"{"context":{"history":false}}"#,
        r#"{"last_turn_id":"prior"}"#,
        r#"{"native_commits":[]}"#,
    ] {
        ctx.store()
            .write_scoped("sessions/session.json", bytes.as_bytes())?;
        internal("session");
    }
    ctx.store().write_scoped("sessions/session.json", b"{}")?;
    assert!(load_transcript(&ctx, "session").is_err());
    store_checkpoint(&ctx, &checkpoint())?;
    internal("session");
    ctx.store()
        .write_scoped("sessions/session_exec-fork.json", b"{}")?;
    internal("session_exec-fork");
    std::fs::create_dir(ctx.store().resolve("sessions/unreadable.json")?)?;
    internal("unreadable");
    Ok(())
}

#[test]
fn positional_session_upload_cannot_supply_a_response_receipt() {
    let root = tempfile::tempdir().unwrap();
    let ctx = context(root.path());
    let data = br#"[[{"prompt":"old","response":"reply"}],"t",null,"native",null,null,{"input_tokens":999},null,{"nanos":"999","partial":false}]"#;
    ctx.store()
        .write_scoped("sessions/session.json", data)
        .unwrap();
    let transcript = load_transcript(&ctx, "session").unwrap();
    assert_eq!(transcript.last_response_usage, None);
    assert_eq!(transcript.last_session_api_cost, None);
    assert!(
        serde_json::from_str::<StoredTranscript>(
            r#"{"turns":[],"last_response_usage":[1,2,3,4,true]}"#
        )
        .is_err()
    );
}

#[tokio::test]
async fn boot_recovery_includes_failed_api_attempts_but_preserves_exact_reply_receipts() {
    use jcode_provider_core::SessionApiCost;
    let root = tempfile::tempdir().unwrap();
    let ctx = context(root.path());
    ctx.store()
        .write_scoped(
            "sessions/session.json",
            br#"{"turns":[{"prompt":"old","response":"legacy"}]}"#,
        )
        .unwrap();
    let metrics = recovery_metrics(root.path());
    for (id, nanos, failed, expected_id, expected) in [
        ("first", 10, false, "first", 10),
        ("error", 20, true, "first", 10),
        ("oauth", 0, false, "oauth", 30),
    ] {
        let mut cp = checkpoint();
        cp.pending_turn_id = Some(id.into());
        store_checkpoint(&ctx, &cp).unwrap();
        let executor: TurnExecutor = Arc::new(move |_, _, _| {
            Box::pin(async move {
                live_api_cost_reporter().unwrap()(SessionApiCost {
                    nanos,
                    partial: false,
                });
                anyhow::ensure!(!failed, "failed after inference");
                Ok(TurnResult {
                    usage: None,
                    served_account: None,
                    context: None,
                    response: "ok".into(),
                })
            })
        });
        let result = resume_checkpoint(ctx.clone(), cp.clone(), &executor, None, &metrics).await;
        assert_eq!(result.is_err(), failed);
        let saved = load_transcript(&ctx, "session").unwrap();
        assert_eq!(saved.last_turn_id.as_deref(), Some(expected_id));
        assert_eq!(
            saved.last_session_api_cost,
            Some(SessionApiCost {
                nanos: expected,
                partial: true
            })
        );
        assert!(
            resume_checkpoint(ctx.clone(), cp, &executor, None, &metrics)
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn recovery_failure_cannot_redispatch_and_preserves_transcript() {
    let root = tempfile::tempdir().unwrap();
    let ctx = context(root.path());
    let cp = checkpoint();
    store_checkpoint(&ctx, &cp).unwrap();
    let original = br#"{"turns":[{"prompt":"old","response":"keep me"}]}"#;
    ctx.store()
        .write_scoped("sessions/session.json", original)
        .unwrap();
    let executor: TurnExecutor =
        Arc::new(|_, _, _| Box::pin(async { anyhow::bail!("upstream unavailable") }));
    assert!(
        resume_checkpoint(
            ctx.clone(),
            cp.clone(),
            &executor,
            None,
            &recovery_metrics(root.path())
        )
        .await
        .is_err()
    );
    assert!(scan_inflight_checkpoints(root.path()).is_empty());
    let calls = Arc::new(AtomicUsize::new(0));
    assert!(
        resume_checkpoint(
            ctx.clone(),
            cp,
            &successful_executor(calls.clone()),
            None,
            &recovery_metrics(root.path())
        )
        .await
        .is_err()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        ctx.store().read_scoped("sessions/session.json").unwrap(),
        original
    );
}

#[tokio::test]
async fn recovery_refuses_to_overwrite_a_corrupt_transcript_or_execute_again() {
    let root = tempfile::tempdir().unwrap();
    let ctx = context(root.path());
    let cp = checkpoint();
    store_checkpoint(&ctx, &cp).unwrap();
    ctx.store()
        .write_scoped("sessions/session.json", b"corrupt but recoverable")
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let executor = successful_executor(calls.clone());
    assert!(
        resume_checkpoint(
            ctx.clone(),
            cp,
            &executor,
            None,
            &recovery_metrics(root.path())
        )
        .await
        .is_err()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(scan_inflight_checkpoints(root.path()).len(), 1);
    assert_eq!(
        ctx.store().read_scoped("sessions/session.json").unwrap(),
        b"corrupt but recoverable"
    );
}

#[test]
fn rolling_preflight_error_tracks_only_a_known_session_without_admission() {
    let root = tempfile::tempdir().unwrap();
    let ctx = context(root.path());
    let metrics = recovery_metrics(root.path());
    let errors = TurnErrorSink::new(&ctx, "session", &metrics);
    errors.record("429 Too Many Requests", "rejected");
    assert!(
        !ctx.store()
            .resolve("handoffs/session.lock")
            .unwrap()
            .exists()
    );
    assert!(!root.path().join("gateway-session-usage").exists());
    let mut owner = super::super::session_usage::UsageRecords::load(root.path());
    owner.submitted("test-tenant", "session", "original", None, None, None);
    errors.record("429 Too Many Requests", "rejected");
    let rows = metrics.lock().unwrap().session_usage.snapshot(true);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].last_error.as_ref().unwrap().message,
        "429: rejected"
    );
    assert_eq!(rows[0].prompt_count, Some(1));
    assert_eq!(rows[0].last_prompt.as_deref(), Some("original"));
    assert!(
        metrics.lock().unwrap().session_usage.snapshot(false)[0]
            .last_error
            .is_none()
    );
}

#[tokio::test]
async fn recovery_clears_checkpoint_only_after_appending_the_result() {
    let root = tempfile::tempdir().unwrap();
    let ctx = context(root.path());
    let metrics = recovery_metrics(root.path());
    let cp = checkpoint();
    store_checkpoint(&ctx, &cp).unwrap();
    let mut owner = super::super::session_usage::UsageRecords::load(root.path());
    owner.submitted("test-tenant", "session", &cp.prompt, None, None, None);
    let executor = successful_executor(Arc::new(AtomicUsize::new(0)));
    resume_checkpoint(ctx.clone(), cp, &executor, None, &metrics)
        .await
        .unwrap();
    let rows = metrics.lock().unwrap().session_usage.snapshot(true);
    assert_eq!(rows[0].prompt_count, Some(1));
    assert_eq!(rows[0].provider.as_deref(), Some("anthropic"));
    assert!(scan_inflight_checkpoints(root.path()).is_empty());
    let saved = load_transcript(&ctx, "session").unwrap();
    assert_eq!(saved.turns.len(), 1);
    assert_eq!(saved.turns[0].response, "answer");
}

#[tokio::test]
async fn recovery_preserves_native_request_and_commits_native_result() {
    let root = tempfile::tempdir().unwrap();
    let ctx = context(root.path());
    let native = serde_json::json!({
        "allow_account_failover": false,
        "history": [
            {"role":"user", "content":[{"type":"text", "text":"first"}]},
            {"role":"assistant", "content":[{"type":"tool_use", "id":"call", "name":"read", "input":{"file_path":"image.png"}}]},
            {"role":"user", "content":[{"type":"tool_result", "tool_use_id":"call", "content":"exact output"}]}
        ],
        "system": "tenant-only override",
        "current_message": {"role":"user", "content":[{"type":"image", "media_type":"image/png", "data":"original-base64"}]}
    });
    let mut cp = checkpoint();
    cp.context = Some(serde_json::from_value(native.clone()).unwrap());
    store_checkpoint(&ctx, &cp).unwrap();
    let recovered = scan_inflight_checkpoints(root.path()).pop().unwrap();
    let expected = serde_json::to_value(&cp.context).unwrap();
    let executor: TurnExecutor = Arc::new(move |ctx, sid, req| {
        assert_eq!(ctx.tenant_id().as_key(), "test-tenant");
        assert_eq!(sid, "session");
        assert_eq!(serde_json::to_value(&req.context).unwrap(), expected);
        Box::pin(async move {
            Ok(TurnResult {
                usage: None,
                served_account: None,
                response: "native answer".into(),
                context: req.context,
            })
        })
    });
    resume_checkpoint(
        ctx.clone(),
        recovered,
        &executor,
        None,
        &recovery_metrics(root.path()),
    )
    .await
    .unwrap();
    let saved = load_transcript(&ctx, "session").unwrap();
    let baseline = saved.relay_history.as_ref().unwrap();
    assert_eq!(baseline.len(), 5);
    assert_eq!(baseline[3], native["current_message"]);
    assert_eq!(baseline[4]["role"], "assistant");
    assert_eq!(baseline[4]["content"][0]["text"], "native answer");
    assert_eq!(serde_json::to_value(saved.context).unwrap(), native);
    assert_eq!(saved.turns[0].response, "native answer");
    assert!(scan_inflight_checkpoints(root.path()).is_empty());
}

#[test]
fn old_prompt_only_requests_and_checkpoints_still_decode() {
    let request: TurnRequest =
        serde_json::from_value(serde_json::json!({"prompt":"legacy"})).unwrap();
    assert!(request.context.is_none());
    let mut value = serde_json::to_value(checkpoint()).unwrap();
    value.as_object_mut().unwrap().remove("context");
    let object = value.as_object_mut().unwrap();
    assert!(object.remove("in_flight").is_none());
    let legacy = object.remove("unfinished").unwrap();
    object.insert("in_flight".into(), legacy);
    object.remove("pending_dispatch");
    object.remove("pending_turn_id");
    object.remove("grant_provider");
    let checkpoint: TurnCheckpoint = serde_json::from_value(value).unwrap();
    assert!(checkpoint.context.is_none());
    assert!(!checkpoint.can_dispatch());
}

#[tokio::test]
async fn boot_renewal_requires_the_current_queued_provider_proof() -> Result<()> {
    let root = tempfile::tempdir()?;
    let metrics = recovery_metrics(root.path());
    let signer = TenantGrantSigner::new(SecretString::new("test-signer"));
    let before = now_unix_s();
    let ctx = TenantContext::hosted(
        TenantId::remote("test-tenant")?,
        root.path(),
        "unused",
        &signer,
        "anthropic",
        FIXED_PROXY_GRANT_TTL_SECS,
    )?;
    let crate::CredentialTransport::AuthProxy { grant, .. } = ctx.transport() else {
        unreachable!()
    };
    let original = grant.current()?;
    let (_, _, expiry) = signer.verify_with_expiry(original.expose())?;
    assert!((before + 86_400..=now_unix_s() + 86_400).contains(&expiry));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let executor = TenantContext::with_turn_grants(
        Arc::new(move |ctx, _, _| {
            let crate::CredentialTransport::AuthProxy { grant, .. } = ctx.transport() else {
                unreachable!()
            };
            tx.send((grant.clone(), grant.current().unwrap())).unwrap();
            Box::pin(async {
                Ok(TurnResult {
                    usage: None,
                    served_account: None,
                    context: None,
                    response: "answer".into(),
                })
            })
        }),
        signer.clone(),
    );
    let cp = checkpoint();
    let path = "sessions/session.checkpoint.json";
    let reject_admission: TurnAdmission = Arc::new(|_, _| panic!("unproven boot admission"));
    for proof in [None, Some("anthropic#2"), Some("openai")] {
        let mut held = cp.clone();
        held.grant_provider = proof.map(str::to_owned);
        store_checkpoint(&ctx, &held)?;
        let bytes = ctx.store().read_scoped(path)?;
        assert!(scan_inflight_checkpoints(root.path()).is_empty());
        // Also try the old, valid inventory snapshot. The on-disk proof
        // changed without changing the queue ID, so the lease must reject it.
        for inventory in [held, cp.clone()] {
            assert!(
                resume_checkpoint(
                    ctx.clone(),
                    inventory,
                    &executor,
                    Some(&reject_admission),
                    &metrics
                )
                .await
                .is_err()
            );
            assert_eq!(ctx.store().read_scoped(path)?, bytes);
        }
    }
    assert_eq!(metrics.lock().unwrap().total_turns, 0);
    assert!(
        ctx.store()
            .read_optional("sessions/session.json")?
            .is_none()
    );
    store_checkpoint(&ctx, &cp)?;
    let mut stale = cp.clone();
    stale.grant_provider = None;
    assert!(
        resume_checkpoint(ctx.clone(), stale, &executor, None, &metrics)
            .await
            .is_err()
    );
    assert!(rx.try_recv().is_err());
    resume_checkpoint(ctx.clone(), cp.clone(), &executor, None, &metrics).await?;
    let (ended, issued) = rx.try_recv()?;
    assert!(ended.current().is_err());
    let (tenant, scope, expiry) = signer.verify_with_expiry(issued.expose())?;
    assert_eq!(
        (tenant.as_str(), scope.as_str()),
        ("test-tenant", "anthropic")
    );
    assert!((before + 300..=now_unix_s() + 300).contains(&expiry));
    assert!(
        resume_checkpoint(ctx.clone(), cp, &executor, None, &metrics)
            .await
            .is_err()
    );
    assert!(rx.try_recv().is_err());
    Ok(())
}

#[tokio::test]
async fn boot_dispatch_requires_the_current_unclaimed_queue_entry_and_lease() {
    let root = tempfile::tempdir().unwrap();
    let ctx = context(root.path());
    let cp = checkpoint();
    store_checkpoint(&ctx, &cp).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let executor = successful_executor(calls.clone());
    let lease = handoff::Lease::acquire(&ctx, "session").unwrap().unwrap();
    assert!(
        resume_checkpoint(
            ctx.clone(),
            cp.clone(),
            &executor,
            None,
            &recovery_metrics(root.path())
        )
        .await
        .is_err()
    );
    drop(lease);
    assert!(
        resume_checkpoint(
            ctx.clone(),
            checkpoint(),
            &executor,
            None,
            &recovery_metrics(root.path())
        )
        .await
        .is_err()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(scan_inflight_checkpoints(root.path()).len(), 1);
    // Simulate a crash immediately after permission to execute was consumed.
    seal_dispatch(&ctx, &cp, Outcome::Executing).unwrap();
    assert!(scan_inflight_checkpoints(root.path()).is_empty());
    assert!(
        resume_checkpoint(ctx, cp, &executor, None, &recovery_metrics(root.path()))
            .await
            .is_err()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

async fn live_turn(
    ctx: TenantContext,
    executor: Option<TurnExecutor>,
) -> (String, Arc<StdMutex<GatewayMetrics>>) {
    live_turn_with(ctx, executor, false).await
}

async fn live_turn_with(
    ctx: TenantContext,
    executor: Option<TurnExecutor>,
    stream_events: bool,
) -> (String, Arc<StdMutex<GatewayMetrics>>) {
    admitted_turn(ctx, executor, stream_events, None, br#"{"prompt":"hello"}"#).await
}

async fn admitted_turn(
    ctx: TenantContext,
    executor: Option<TurnExecutor>,
    stream_events: bool,
    admission: Option<TurnAdmission>,
    body: &'static [u8],
) -> (String, Arc<StdMutex<GatewayMetrics>>) {
    let metrics = Arc::new(StdMutex::new(GatewayMetrics::new(
        "http://unused".into(),
        ctx.store().root().to_path_buf(),
    )));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (mut server, _) = listener.accept().await.unwrap();
    let task_metrics = metrics.clone();
    let task = tokio::spawn(async move {
        handle_live_turn(
            &mut server,
            &ctx,
            "session",
            body,
            Some("live-turn"),
            None,
            None,
            admission,
            executor,
            None,
            stream_events,
            true,
            false,
            Default::default(),
            None,
            task_metrics,
        )
        .await
        .unwrap();
    });
    let mut response = String::new();
    client.read_to_string(&mut response).await.unwrap();
    task.await.unwrap();
    (response, metrics)
}

#[tokio::test]
async fn streaming_upgrade_wait_is_unmetered_and_runs_once() {
    let root = tempfile::tempdir().unwrap();
    let ctx = context(root.path());
    let calls = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(tokio::sync::Notify::new());
    let waiting = Arc::new(tokio::sync::Notify::new());
    let admission: TurnAdmission = {
        let gate = gate.clone();
        let waiting = waiting.clone();
        Arc::new(move |_, _| {
            let gate = gate.clone();
            let waiting = waiting.clone();
            Box::pin(async move {
                waiting.notify_one();
                gate.notified().await;
                Ok(Arc::new(()) as Arc<dyn Send + Sync>)
            })
        })
    };
    let task = tokio::spawn(admitted_turn(
        ctx.clone(),
        Some(successful_executor(calls.clone())),
        true,
        Some(admission),
        br#"{"prompt":"hello"}"#,
    ));
    tokio::time::timeout(std::time::Duration::from_secs(5), waiting.notified())
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let ledger = ctx.store().root().join("serverless-usage/usage.json");
    assert!(!ledger.exists());
    assert_eq!(scan_inflight_checkpoints(root.path()).len(), 1);
    gate.notify_one();
    let (response, _) = task.await.unwrap();
    assert!(response.contains("answer"), "{response}");
    assert!(ledger.exists());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn cross_generation_owner_blocks_replay_until_release() {
    let root = tempfile::tempdir().unwrap();
    let ctx = context(root.path());
    let owner = handoff::Lease::acquire(&ctx, "session").unwrap().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let executor = successful_executor(calls.clone());
    let (response, _) = live_turn_with(ctx.clone(), Some(executor.clone()), true).await;
    assert!(response.starts_with("HTTP/1.1 409"));
    assert!(response.ends_with("session already has an active turn"));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    drop(owner);
    let (response, _) = live_turn(ctx, Some(executor)).await;
    assert!(response.starts_with("HTTP/1.1 200"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn broken_lease_storage_is_not_a_busy_session() {
    let root = tempfile::tempdir().unwrap();
    let ctx = context(root.path());
    ctx.store()
        .write_scoped("handoffs", b"invalid directory")
        .unwrap();
    let (response, _) = live_turn(ctx, None).await;
    assert!(response.starts_with("HTTP/1.1 500"), "{response}");
    assert!(response.ends_with("session lease unavailable"));
}

#[tokio::test]
async fn failed_checkpoint_write_returns_500_without_executing_and_settles_metrics() {
    let root = tempfile::tempdir().unwrap();
    let ctx = context(root.path());
    std::fs::create_dir_all(
        ctx.store()
            .resolve("sessions/session.checkpoint.json")
            .unwrap(),
    )
    .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let (response, metrics) = live_turn(ctx, Some(successful_executor(calls.clone()))).await;
    assert!(response.starts_with("HTTP/1.1 500"), "{response}");
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let metrics = metrics.lock().unwrap();
    assert_eq!(metrics.active_turns, 0);
    assert_eq!(metrics.failed_turns, 1);
    assert!(!metrics.recent_turns[0].ok);
}

#[tokio::test]
async fn anthropic_byok_rate_limit_returns_429_preserves_error_and_settles_metrics() {
    const UPSTREAM_ERROR: &str = "Anthropic BYOK error (429 Too Many Requests): This request would exceed your account's rate limit";
    let root = tempfile::tempdir().unwrap();
    let ctx = context(root.path());
    let executor: TurnExecutor =
        Arc::new(|_, _, _| Box::pin(async { Err(anyhow::anyhow!(UPSTREAM_ERROR)) }));

    let (response, metrics) = live_turn(ctx, Some(executor)).await;
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    assert!(
        headers.starts_with("HTTP/1.1 429 Too Many Requests\r\n"),
        "{response}"
    );
    assert!(body.contains(UPSTREAM_ERROR), "{body}");
    let metrics = metrics.lock().unwrap();
    assert_eq!(metrics.active_turns, 0);
    assert_eq!(metrics.total_turns, 1);
    assert_eq!(metrics.failed_turns, 1);
    assert_eq!(metrics.recent_turns.len(), 1);
    assert!(!metrics.recent_turns[0].ok);
    assert_eq!(metrics.recent_turns[0].status, "429 Too Many Requests");
    assert!(scan_inflight_checkpoints(root.path()).is_empty());
}

#[tokio::test]
async fn only_an_unambiguous_missing_worker_slot_is_a_setup_conflict() {
    const OLD: &str = "No tokens/providers left: no usable provider right now. Anthropic/OpenAI usage may be exhausted and GitHub Copilot is not authenticated or currently unavailable. Details: Anthropic: not configured Use `/usage` to check limits and `/login <provider>` to re-authenticate.";
    let root = tempfile::tempdir().unwrap();
    for message in [OLD, jcode_provider_core::failover::MISSING_PROVIDER] {
        let wrapped = anyhow::anyhow!("{message}").context("hosted turn not replayable");
        assert!(!missing_worker_login(&wrapped));
        for stream in [false, true] {
            let executor: TurnExecutor =
                Arc::new(move |_, _, _| Box::pin(async move { anyhow::bail!("{message}") }));
            let (wire, metrics) = admitted_turn(
                context(root.path()),
                Some(executor),
                stream,
                None,
                br#"{"prompt":"hello","provider":"worker"}"#,
            )
            .await;
            assert!(wire.contains("409 Conflict"), "{wire}");
            assert!(wire.contains("/login") && wire.contains("/model"), "{wire}");
            assert!(!wire.contains("exhausted"));
            let metrics = metrics.lock().unwrap();
            assert_eq!(metrics.recent_turns[0].status, "409 Conflict");
            assert_eq!(metrics.total_turns, 1);
            assert_eq!(metrics.active_turns, 0);
            assert!(scan_inflight_checkpoints(root.path()).is_empty());
        }
    }
    let mixed = OLD.replace("Details: ", "Details: OpenAI: usage limit reached | ");
    let error = anyhow::anyhow!(mixed);
    assert!(!missing_worker_login(&error));
    assert_eq!(upstream_failure_status(&error), "429 Too Many Requests");
    let native: TurnExecutor = Arc::new(|_, _, _| Box::pin(async { anyhow::bail!(OLD) }));
    let (wire, _) = live_turn(context(root.path()), Some(native)).await;
    assert!(wire.starts_with("HTTP/1.1 502"));
}

#[tokio::test]
async fn missing_vault_account_is_recorded_only_in_admin_session_usage() {
    let root = tempfile::tempdir().unwrap();
    let ctx = context(root.path());
    let executor: TurnExecutor = Arc::new(|_, _, _| {
        Box::pin(async {
            anyhow::bail!(
                "token=test-secret: selected serverless account is not in the uploaded vault"
            )
        })
    });
    let (response, metrics) = live_turn(ctx, Some(executor)).await;
    assert!(response.starts_with("HTTP/1.1 409"));
    let metrics = metrics.lock().unwrap();
    assert_eq!(
        metrics.session_usage.snapshot(true)[0].prompt_count,
        Some(1)
    );
    let error = metrics.session_usage.snapshot(true)[0]
        .last_error
        .clone()
        .unwrap();
    assert_eq!(
        error.message,
        "409: [redacted] selected serverless account is not in the uploaded vault"
    );
    assert!(error.at_unix_s <= now_unix_s());
    assert!(
        metrics.session_usage.snapshot(false)[0]
            .last_error
            .is_none()
    );
}

#[tokio::test]
async fn proxy_connection_failure_returns_502_and_settles_metrics() {
    let root = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let ctx = TenantContext::remote(
        TenantId::remote("test-tenant").unwrap(),
        root.path(),
        format!("http://{address}"),
        SecretString::new("test-grant"),
    )
    .unwrap();
    let (response, metrics) = live_turn(ctx, None).await;
    assert!(response.starts_with("HTTP/1.1 502"), "{response}");
    let metrics = metrics.lock().unwrap();
    assert_eq!(metrics.active_turns, 0);
    assert_eq!(metrics.failed_turns, 1);
    assert!(scan_inflight_checkpoints(root.path()).is_empty());
}

#[tokio::test]
async fn exhausted_hours_returns_structured_402_without_invoking_executor_or_recovery() {
    let root = tempfile::tempdir().unwrap();
    let ctx = context(root.path());
    let calls = Arc::new(AtomicUsize::new(0));
    let executor = successful_executor(calls.clone());
    let (first, _) = live_turn(ctx.clone(), Some(executor.clone())).await;
    assert!(first.starts_with("HTTP/1.1 200"), "{first}");
    let path = ctx.store().root().join("serverless-usage/usage.json");
    let mut ledger: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    ledger["used_ms"] = serde_json::json!(180_000_000);
    std::fs::write(&path, serde_json::to_vec(&ledger).unwrap()).unwrap();
    calls.store(0, Ordering::SeqCst);
    let (response, metrics) = live_turn(ctx.clone(), Some(executor.clone())).await;
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    assert!(
        head.starts_with("HTTP/1.1 402 Payment Required"),
        "{response}"
    );
    assert!(head.contains("application/json"), "{head}");
    let body: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(body["code"], "serverless_hours_exhausted");
    assert_eq!(body["used_seconds"], 180_000.0);
    assert_eq!(body["limit_seconds"], 180_000.0);
    assert_eq!(body["remaining_seconds"], 0.0);
    assert_eq!(body["upgrade_url"], "https://jcode.sh/pricing");
    assert!(body["reset_at_unix_s"].as_u64().unwrap() > now_unix_s());
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(metrics.lock().unwrap().active_turns, 0);
    assert!(scan_inflight_checkpoints(root.path()).is_empty());
    let cp = checkpoint();
    store_checkpoint(&ctx, &cp).unwrap();
    let error = resume_checkpoint(ctx, cp, &executor, None, &recovery_metrics(root.path()))
        .await
        .unwrap_err();
    assert!(
        error
            .downcast_ref::<super::super::usage::Exhausted>()
            .is_some()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

fn sse_events(response: &str) -> Vec<serde_json::Value> {
    let (headers, body) = response.split_once("\r\n\r\n").unwrap();
    assert!(headers.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
    assert!(
        headers.contains("Content-Type: text/event-stream"),
        "{headers}"
    );
    body.lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|data| serde_json::from_str(data).unwrap())
        .collect()
}

#[tokio::test]
async fn plain_receipt_persists_only_safe_native_models_and_clears_stale_metadata() {
    let root = tempfile::tempdir().unwrap();
    let ctx = context(root.path());
    for (model, expected) in [
        ("claude-actual", Some("claude-actual")),
        ("bad\nmodel", None),
    ] {
        let executor: TurnExecutor = Arc::new(move |_, _, _| {
            Box::pin(async move {
                Ok(TurnResult {
                    response: "reply".into(),
                    context: None,
                    served_account: Some("claude:work".into()),
                    usage: Some(TurnUsage {
                        response_usage: None,
                        model: model.into(),
                        tokens: None,
                        input_tokens: None,
                        output_tokens: None,
                        api_cost_usd: None,
                        execution_env: Some("private".into()),
                        execution_env_local: None,
                    }),
                })
            })
        });
        let (response, _) = live_turn(ctx.clone(), Some(executor)).await;
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        assert!(headers.starts_with("HTTP/1.1 200"), "{response}");
        let body: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(body.get("served_model").and_then(|v| v.as_str()), expected);
        assert_eq!(body["served_account"], "claude:work");
        assert!(body.get("usage").is_none() && !response.contains("private"));
        let saved = load_transcript(&ctx, "session").unwrap();
        assert_eq!(saved.last_served_model.as_deref(), expected);
    }
    assert!(receipt_model("worker", "gpt-client-supplied").is_none());
}

#[tokio::test]
async fn streaming_turn_sends_live_text_then_the_plain_result() {
    let root = tempfile::tempdir().unwrap();
    let ctx = context(root.path());
    let executor: TurnExecutor = Arc::new(|_, _, req| {
        Box::pin(async move {
            let text = crate::gateway::live_text_reporter().unwrap();
            text("Hel");
            tokio::time::sleep(Duration::from_millis(80)).await;
            text("lo");
            tokio::time::sleep(Duration::from_millis(80)).await;
            Ok(TurnResult {
                usage: None,
                served_account: Some("claude:work".into()),
                response: "Hello".into(),
                context: req.context,
            })
        })
    });
    let (response, metrics) = live_turn_with(ctx, Some(executor), true).await;
    let events = sse_events(&response);
    let streamed: String = events
        .iter()
        .filter(|e| e["type"] == "progress")
        .filter_map(|e| e["text"].as_str())
        .collect();
    assert_eq!(streamed, "Hello");
    assert!(events.iter().filter(|e| e["type"] == "progress").count() >= 2);
    let end = events.last().unwrap();
    assert_eq!(end["type"], "end");
    assert_eq!(end["status"], "200 OK");
    let body: serde_json::Value = serde_json::from_str(end["body"].as_str().unwrap()).unwrap();
    assert_eq!(body["response"], "Hello");
    assert_eq!(body["served_account"], "claude:work");
    assert_eq!(metrics.lock().unwrap().active_turns, 0);
}

#[tokio::test]
async fn late_vault_conflicts_preserve_completed_tools_and_do_not_masquerade_as_502() {
    use jcode_provider_core::recovery::{TurnStop, turn_stop};
    for streaming in [false, true] {
        for fault in [
            VaultRouteError::Missing,
            VaultRouteError::ExactManifestMissing,
            VaultRouteError::RenewalUnavailable,
            VaultRouteError::Exhausted,
            VaultRouteError::CoolingDown,
            VaultRouteError::PoolUnavailable,
            VaultRouteError::RevisionChanged,
        ] {
            let root = tempfile::tempdir().unwrap();
            let executor: TurnExecutor = Arc::new(move |_, _, _| {
                Box::pin(async move {
                    let sync = LiveVaultSync::capture();
                    assert!(!sync.request());
                    live_event_reporter().unwrap()(LiveTurnEvent::ToolDone {
                        id: "write".into(),
                        output: "applied".into(),
                        is_error: false,
                    });
                    if fault == VaultRouteError::Missing {
                        assert!(sync.request());
                        assert!(sync.request());
                    }
                    Err(fault.into())
                })
            });
            let (response, metrics) =
                live_turn_with(context(root.path()), Some(executor), streaming).await;
            let body = if streaming {
                let frames = sse_events(&response);
                let end = frames.last().unwrap();
                assert_eq!(end["status"], "409 Conflict");
                assert_eq!(
                    frames
                        .iter()
                        .filter(|event| event["vault_sync_requested"] == true)
                        .count(),
                    usize::from(fault == VaultRouteError::Missing)
                );
                end["body"].as_str().unwrap().to_owned()
            } else {
                assert!(response.starts_with("HTTP/1.1 409 Conflict"));
                response.split_once("\r\n\r\n").unwrap().1.to_owned()
            };
            assert_eq!(turn_stop(&body), Some(TurnStop::CommittedWork));
            assert!(body.ends_with(fault.message()));
            assert!(scan_inflight_checkpoints(root.path()).is_empty());
            assert_eq!(
                metrics.lock().unwrap().recent_turns[0].status,
                "409 Conflict"
            );
        }
    }
}

#[tokio::test]
async fn typed_missing_tool_receipts_are_conflicts_not_transient_upstream_failures() {
    use jcode_provider_core::recovery::{TurnStop, turn_stop};
    use jcode_tool_types::{ToolOutput, UnknownToolOutcome};
    for streaming in [false, true] {
        for committed in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let executor: TurnExecutor = Arc::new(move |_, _, _| {
                Box::pin(async move {
                    if committed {
                        live_event_reporter().unwrap()(LiveTurnEvent::ToolExec {
                            id: "inspect".into(),
                        });
                    }
                    Err(anyhow::Error::new(
                        UnknownToolOutcome::new(if committed {
                            "execution worker disconnected"
                        } else {
                            "Missing batch receipts for 3 (bg). Do not repeat the batch."
                        })
                        .with_partial(ToolOutput::new("private completed sibling")),
                    )
                    .context("tool completion"))
                })
            });
            let (response, metrics) =
                live_turn_with(context(root.path()), Some(executor), streaming).await;
            let body = if streaming {
                let end = sse_events(&response).pop().unwrap();
                assert_eq!(end["status"], "409 Conflict");
                end["body"].as_str().unwrap().to_owned()
            } else {
                assert!(response.starts_with("HTTP/1.1 409 Conflict"));
                response.split_once("\r\n\r\n").unwrap().1.to_owned()
            };
            assert_eq!(turn_stop(&body), Some(TurnStop::Unknown));
            assert!(body.contains(HOSTED_NO_REPLAY));
            assert!(body.contains(if committed {
                "execution worker disconnected"
            } else {
                "Do not repeat the batch"
            }));
            assert!(!body.contains("private completed sibling"));
            assert!(scan_inflight_checkpoints(root.path()).is_empty());
            assert_eq!(
                metrics.lock().unwrap().recent_turns[0].status,
                "409 Conflict"
            );
        }
    }
    let imitation = UnknownToolOutcome::new("execution worker disconnected").to_string();
    for committed in [false, true] {
        assert_eq!(
            execution_failure(anyhow::Error::msg(imitation.clone()), committed).0,
            "502 Bad Gateway"
        );
    }
}

#[tokio::test]
async fn failure_after_tool_is_never_a_preflight_rejection() {
    for streaming in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let ctx = context(root.path());
        let executor: TurnExecutor = Arc::new(|ctx, _, _| {
            Box::pin(async move {
                let saved: TurnCheckpoint = serde_json::from_slice(
                    &ctx.store()
                        .read_scoped("sessions/session.checkpoint.json")?,
                )?;
                assert!(!saved.can_dispatch());
                let report = live_event_reporter().unwrap();
                report(LiveTurnEvent::ToolDone {
                    id: "done".into(),
                    output: "applied".into(),
                    is_error: false,
                });
                anyhow::bail!("429 Too Many Requests")
            })
        });
        let (response, _) = live_turn_with(ctx, Some(executor), streaming).await;
        assert!(response.contains("502 Bad Gateway"), "{response}");
        assert!(response.contains(HOSTED_NO_REPLAY), "{response}");
        assert!(scan_inflight_checkpoints(root.path()).is_empty());
    }
}

#[tokio::test]
async fn terminal_failure_outranks_quota_even_without_a_live_progress_packet() {
    use jcode_provider_core::recovery::{TurnStop, turn_stop};
    for streaming in [false, true] {
        for after_tool in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let executor: TurnExecutor = Arc::new(move |_, _, _| {
                Box::pin(async move {
                    if after_tool {
                        live_event_reporter().unwrap()(LiveTurnEvent::ToolExec {
                            id: "wrote".into(),
                        });
                        return Err(super::super::usage::Exhausted {
                            code: "serverless_hours_exhausted",
                            used_seconds: 1.0,
                            limit_seconds: 1.0,
                            remaining_seconds: 0.0,
                            reset_at_unix_s: 42,
                            upgrade_url: "https://jcode.sh/pricing",
                        }
                        .into());
                    }
                    anyhow::bail!(
                        "429 Too Many Requests: sk-private {} tool outcome unknown: lost reply",
                        "provider detail ".repeat(100)
                    )
                })
            });
            let (response, _) =
                live_turn_with(context(root.path()), Some(executor), streaming).await;
            let body = if streaming {
                let end = sse_events(&response).pop().unwrap();
                assert_eq!(end["status"], "502 Bad Gateway");
                end["body"].as_str().unwrap().to_owned()
            } else {
                assert!(
                    response.starts_with("HTTP/1.1 502 Bad Gateway"),
                    "{response}"
                );
                response.split_once("\r\n\r\n").unwrap().1.to_owned()
            };
            let expected = if after_tool {
                TurnStop::CommittedWork
            } else {
                TurnStop::Unknown
            };
            assert_eq!(turn_stop(&body), Some(expected), "{body}");
            assert!(!body.contains("sk-private"));
            assert!(body.len() < 700);
        }
    }
}

#[tokio::test]
async fn streaming_turn_reports_failures_in_the_end_event() {
    let root = tempfile::tempdir().unwrap();
    let ctx = context(root.path());
    let executor: TurnExecutor = Arc::new(|_, _, _| {
        Box::pin(async {
            Err(anyhow::anyhow!(
                "Anthropic BYOK error (429 Too Many Requests): slow down"
            ))
        })
    });
    let (response, metrics) = live_turn_with(ctx, Some(executor), true).await;
    let end = sse_events(&response).pop().unwrap();
    assert_eq!(end["type"], "end");
    assert_eq!(end["status"], "429 Too Many Requests");
    assert!(end["body"].as_str().unwrap().contains("slow down"));
    let metrics = metrics.lock().unwrap();
    assert_eq!(metrics.failed_turns, 1);
    assert_eq!(metrics.active_turns, 0);
}

#[tokio::test]
async fn recovery_rejects_foreign_and_completed_checkpoints_before_execution() {
    let root = tempfile::tempdir().unwrap();
    let ctx = context(root.path());
    let calls = Arc::new(AtomicUsize::new(0));
    let executor = successful_executor(calls.clone());
    let mut foreign = checkpoint();
    foreign.tenant_id = "other".into();
    assert!(store_checkpoint(&ctx, &foreign).is_err());
    let mut completed = checkpoint();
    completed.in_flight = false;
    for cp in [foreign, completed] {
        assert!(
            resume_checkpoint(
                ctx.clone(),
                cp,
                &executor,
                None,
                &recovery_metrics(root.path())
            )
            .await
            .is_err()
        );
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(!ctx.store().root().exists());
}

#[tokio::test]
async fn lease_rejects_foreign_receipts_without_consuming_even_expired_state() {
    let root = tempfile::tempdir().unwrap();
    let a = context(root.path());
    let b = TenantContext::remote(
        TenantId::remote("other").unwrap(),
        root.path(),
        "unused",
        SecretString::new("fixture"),
    )
    .unwrap();
    let request: TurnRequest = serde_json::from_str(r#"{"prompt":"hello"}"#).unwrap();
    let lease_a = handoff::Lease::acquire(&a, "shared").unwrap().unwrap();
    let lease_b = handoff::Lease::acquire(&b, "shared").unwrap().unwrap();
    let secret = serde_json::json!({"owner":"a"});
    let body = serde_json::to_vec(&request).unwrap();
    let token = lease_a
        .publish(
            "turn",
            &request,
            &body,
            a.grant_provider.as_deref(),
            secret.clone(),
            None,
        )
        .await
        .unwrap();
    let resume = Some(handoff::Resume {
        token: &token,
        body: &body,
        scope: None,
        grant_provider: a.grant_provider.as_deref(),
    });
    let path = "handoffs/shared.json";
    let bytes = a.store().read_scoped(path).unwrap();
    b.store().replace_scoped(path, &bytes).unwrap();
    assert!(lease_b.admit("turn", resume).await.is_err());
    assert_eq!(b.store().read_scoped(path).unwrap(), bytes);
    let mut stale: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    stale["expires"] = 0.into();
    let stale = serde_json::to_vec(&stale).unwrap();
    b.store().replace_scoped(path, &stale).unwrap();
    assert!(lease_b.admit("new", None).await.is_err());
    assert_eq!(b.store().read_scoped(path).unwrap(), stale);
    assert_eq!(
        lease_a.admit("turn", resume).await.unwrap().unwrap().state,
        secret
    );
    assert!(lease_a.admit("turn", resume).await.is_err());
}

#[test]
fn recovery_inventory_requires_matching_directory_and_filename() {
    let root = tempfile::tempdir().unwrap();
    let ctx = context(root.path());
    let cp = checkpoint();
    let bytes = serde_json::to_vec(&cp).unwrap();
    let other =
        crate::TenantStore::for_tenant(root.path(), TenantId::remote("other").unwrap()).unwrap();
    other
        .write_scoped("sessions/session.checkpoint.json", &bytes)
        .unwrap();
    ctx.store()
        .write_scoped("sessions/other.checkpoint.json", &bytes)
        .unwrap();
    assert!(scan_inflight_checkpoints(root.path()).is_empty());
    store_checkpoint(&ctx, &cp).unwrap();
    assert_eq!(scan_inflight_checkpoints(root.path()).len(), 1);
}

#[tokio::test]
async fn result_lookup_only_returns_the_exact_committed_turn() {
    let root = tempfile::tempdir().unwrap();
    let ctx = context(root.path());
    let calls = Arc::new(AtomicUsize::new(0));
    let (response, metrics) = live_turn_with(
        context(root.path()),
        Some(successful_executor(calls.clone())),
        true,
    )
    .await;
    assert!(response.contains("X-Jcode-Turn-Result: v1"));
    for (session, id, status) in [
        ("session", "live-turn", 200),
        ("session", "other", 404),
        ("other", "live-turn", 404),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (mut server, _) = listener.accept().await.unwrap();
        handle_result(
            &mut server,
            &ctx,
            "GET",
            session,
            id,
            Default::default(),
            &metrics,
        )
        .await
        .unwrap();
        drop(server);
        let mut wire = String::new();
        client.read_to_string(&mut wire).await.unwrap();
        assert!(wire.starts_with(&format!("HTTP/1.1 {status} ")), "{wire}");
        assert_eq!(wire.contains("answer"), status == 200);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
