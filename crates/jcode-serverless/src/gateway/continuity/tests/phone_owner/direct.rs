//! Direct Cloud reopens a `session_exec-` chat without the native continuity view.
use super::*;

const SESSION: &str = "JCODE_TEST_DIRECT_SESSION";
const START: &str = "JCODE_TEST_DIRECT_START";
const CLIENT_ID: &str = "ios-9";

#[derive(Default)]
struct Execution {
    submissions: AtomicUsize,
    calls: AtomicUsize,
    started: Notify,
    finish: Notify,
}

struct Direct {
    gateway: ServerlessGateway,
    client: Client,
    signer: TenantGrantSigner,
    grant: SecretString,
    execution: Arc<Execution>,
}

impl Direct {
    async fn start(root: PathBuf) -> Result<Self> {
        let signer = TenantGrantSigner::new(SecretString::new("continuity"));
        let execution = Arc::new(Execution::default());
        let (auth, executor) = (execution.clone(), execution.clone());
        let handlers = GatewayHandlers {
            admin_token: Some(SecretString::new("drain-test")),
            mobile_models: Some(|_| vec![]),
            account_verifier: Some(Arc::new(move |token| {
                // Count authenticated /v1/mobile/turn attempts, even a replay rejected
                // by the lease before it could reach the executor.
                auth.submissions.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    ensure!(token == "owner");
                    TenantId::remote(&token)
                })
            })),
            turn_executor: Some(Arc::new(move |ctx, id, request| {
                let executor = executor.clone();
                executor.calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    ensure!(ctx.tenant_id().as_key() == "owner" && request.prompt == "begin");
                    let workspace = ctx.mobile_workspace(&id).unwrap();
                    ensure!(workspace.is_live() && workspace.mobile_id() == Some(id.as_str()));
                    let report = live_event_reporter().unwrap();
                    let mut inbox = live_interleave_receiver().unwrap();
                    report(LiveTurnEvent::Text {
                        text: "working".into(),
                    });
                    executor.started.notify_one();
                    let batch = inbox.recv().await;
                    assert_eq!(batch.len(), 1);
                    let input = &batch[0];
                    assert_eq!(input.content, "follow up");
                    assert_eq!(input.client_id.as_deref(), Some(CLIENT_ID));
                    assert_eq!(input.display_role.as_deref(), Some("user"));
                    assert_eq!(input.images, [("image/png".to_owned(), "AQID".to_owned())]);
                    report(LiveTurnEvent::Interleaved {
                        content: input.content.clone(),
                        display_role: input.display_role.clone(),
                        client_ids: input.client_id.clone().into_iter().collect(),
                    });
                    executor.finish.notified().await;
                    ensure!(live_interleave_taker().unwrap()().is_empty());
                    Ok(TurnResult {
                        response: "finished".into(),
                        context: None,
                        served_account: None,
                        usage: None,
                    })
                })
            })),
            ..Default::default()
        };
        let gateway = ServerlessGateway::start_with_handlers(
            "127.0.0.1:0".parse()?,
            root,
            "unused".into(),
            signer.clone(),
            handlers,
        )
        .await?;
        Ok(Self {
            gateway,
            client: Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(5))
                .build()?,
            grant: signer.issue(&TenantId::remote("owner")?, "anthropic", 600),
            signer,
            execution,
        })
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.gateway.addr())
    }

    async fn cloud(&self, input: Value) -> Result<Value> {
        Ok(self
            .client
            .post(self.url("/v1/mobile/cloud"))
            .header(GRANT_HEADER, self.grant.expose())
            .json(&input)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    fn result(&self, id: &str, turn: &str, grant: &SecretString) -> RequestBuilder {
        self.client
            .get(self.url(&format!("/v1/sessions/{id}/turns/{turn}/result")))
            .header(GRANT_HEADER, grant.expose())
    }

    fn assert_submissions(&self, count: usize) {
        assert_eq!(self.execution.submissions.load(Ordering::SeqCst), count);
        assert_eq!(self.execution.calls.load(Ordering::SeqCst), count);
    }
}

#[tokio::test]
async fn missing_pin_never_turns_a_live_owner_into_a_missing_result() -> Result<()> {
    let root = tempfile::tempdir()?;
    let front = Direct::start(root.path().into()).await?;
    let created = front.cloud(json!({"req":"create_session"})).await?;
    let id = created["event"]["session"]["session_id"].as_str().unwrap();
    let ctx = TenantContext::remote(
        TenantId::remote("owner")?,
        root.path(),
        "unused",
        front
            .signer
            .issue(&TenantId::remote("owner")?, "anthropic", 60),
    )?;
    let locked = handoff::Lease::acquire(&ctx, id)?.unwrap();
    let cp = json!({"session_id":id,"tenant_id":"owner","provider":"anthropic",
        "unfinished":true,"pending_turn_id":FIRST});
    ctx.store().replace_scoped(
        format!("sessions/{id}.checkpoint.json"),
        &serde_json::to_vec(&cp)?,
    )?;
    let read = || front.result(id, FIRST, &front.grant).send();
    let input = || {
        front
            .client
            .post(front.url(&format!("/v1/sessions/{id}/turns/{FIRST}/interleave")))
            .header(GRANT_HEADER, front.grant.expose())
            .json(&json!({"content":"hello","client_id":CLIENT_ID}))
            .send()
    };
    assert_eq!(read().await?.status(), 503);
    assert_eq!(input().await?.status(), 503);
    ctx.store()
        .replace_scoped(format!("sessions/{id}.checkpoint.json"), b"{}")?;
    assert_eq!(read().await?.status(), 503);
    assert_eq!(input().await?.status(), 503);
    drop(locked);
    assert_eq!(read().await?.status(), 404);
    assert_eq!(input().await?.status(), 409);
    front.assert_submissions(0);
    Ok(())
}

#[tokio::test]
async fn direct_cloud_reattaches_to_the_draining_turn() -> Result<()> {
    if let Some(root) = jcode_env::var_os(ROOT) {
        let front = Direct::start(root.into()).await?;
        reopen(
            &front,
            &jcode_env::var(SESSION)?,
            jcode_env::var(START)?.parse()?,
        )
        .await?;
        front.assert_submissions(0);
        return Ok(());
    }
    let root = tempfile::tempdir()?;
    let owner = Direct::start(root.path().into()).await?;
    let created = owner.cloud(json!({"req":"create_session"})).await?;
    let id = created["event"]["session"]["session_id"].as_str().unwrap();
    assert!(id.starts_with("session_exec-"));
    let stream = owner
        .client
        .post(owner.url("/v1/mobile/turn"))
        .header(GRANT_HEADER, owner.grant.expose())
        .header(TURN_ID_HEADER, FIRST)
        .header(STREAM_TURN_HEADER, "1")
        .bearer_auth("owner")
        .json(&json!({"req":"send_message", "session_id":id, "content":"begin"}))
        .send()
        .await?
        .error_for_status()?;
    tokio::time::timeout(Duration::from_secs(3), owner.execution.started.notified()).await?;
    drop(stream);
    let active = owner
        .cloud(json!({"req":"attach_session", "session_id":id}))
        .await?;
    assert_eq!(active["active_turn_id"], FIRST);
    let start = active["active_turn_started_at_ms"].as_u64().unwrap();
    assert!(start > 0);
    owner
        .client
        .post(owner.url("/v1/admin/drain"))
        .header(ADMIN_TOKEN_HEADER, "drain-test")
        .send()
        .await?
        .error_for_status()?;

    let mut child = jcode_env::command(std::env::current_exe()?);
    child
        .args([
            "--exact",
            "gateway::continuity::tests::phone_owner::direct::direct_cloud_reattaches_to_the_draining_turn",
            "--nocapture",
        ])
        .env(ROOT, root.path())
        .env(SESSION, id)
        .env(START, start.to_string())
        .env(PEERS, listener_pin(owner.gateway.addr().port())?)
        .env("JCODE_SERVERLESS_RECOVER_INFLIGHT", "off");
    let run = tokio::task::spawn_blocking(move || child.output()).await??;
    owner.execution.finish.notify_one();
    assert!(
        run.status.success() && String::from_utf8_lossy(&run.stdout).contains("1 passed"),
        "{}\n{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let response = owner.result(id, FIRST, &owner.grant).send().await?;
            if response.status() == 200 {
                let done: Value = response.json().await?;
                assert_eq!(done["session_id"], id);
                assert_eq!(done["turn_id"], FIRST);
                assert_eq!(done["response"], "finished");
                return Ok::<_, anyhow::Error>(());
            }
            assert_eq!(response.status(), 202);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await??;
    let saved = owner
        .cloud(json!({"req":"get_history", "session_id":id}))
        .await?;
    assert!(saved.get("active_turn_id").is_none());
    assert_eq!(
        saved["event"]["messages"],
        json!([
            {"role":"user", "content":"begin"}, {"role":"assistant", "content":"finished"}
        ])
    );
    owner.assert_submissions(1);
    Ok(())
}

async fn reopen(front: &Direct, id: &str, start: u64) -> Result<()> {
    let health: Value = front
        .client
        .get(front.url("/health"))
        .send()
        .await?
        .json()
        .await?;
    assert!(
        health["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("mobile.owner.v1"))
    );
    let attached = front
        .cloud(json!({"req":"attach_session", "session_id":id}))
        .await?;
    assert_eq!(attached["event"]["session"]["session_id"], id);
    assert_eq!(attached["event"]["session"]["status"], "running");
    let history = front
        .cloud(json!({"req":"get_history", "session_id":id}))
        .await?;
    assert_eq!(history["event"]["ev"], "history");
    assert_eq!(history["event"]["session_id"], id);
    for reply in [&attached, &history] {
        assert_eq!(reply["active_turn_id"], FIRST);
        assert_eq!(reply["active_turn_started_at_ms"], start);
    }
    // No transcript has committed yet. It is still the owner's running chat.
    let list = front.cloud(json!({"req":"list_sessions"})).await?;
    let rows = list["event"]["sessions"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["session_id"], id);
    assert_eq!(rows[0]["status"], "running");

    // Unlike native continuity these Direct requests carry no view marker.
    let interleave = |turn: &str, grant: &SecretString| {
        front
            .client
            .post(front.url(&format!("/v1/sessions/{id}/turns/{turn}/interleave")))
            .header(GRANT_HEADER, grant.expose())
            .json(&json!({
                "content":"follow up", "display_role":"user", "client_id":CLIENT_ID,
                "images":[["image/png", "AQID"]]
            }))
    };
    let other = front
        .signer
        .issue(&TenantId::remote("other")?, "anthropic", 600);
    let worker = front
        .signer
        .issue(&TenantId::remote("owner")?, "worker", 600);
    let result = || front.result(id, FIRST, &front.grant);
    for read in [
        front.result(id, THIRD, &front.grant),
        front.result(id, FIRST, &other),
        front.result(id, FIRST, &worker),
        result().header(VIEW, "mobile"),
        result().header("x-jcode-phone-local", "1"),
    ] {
        assert_eq!(read.send().await?.status(), 404);
    }
    for write in [
        interleave(THIRD, &front.grant),
        interleave(FIRST, &other),
        interleave(FIRST, &worker),
        interleave(FIRST, &front.grant).header(VIEW, "mobile"),
        interleave(FIRST, &front.grant).header("x-jcode-phone-local", "1"),
    ] {
        assert_eq!(write.send().await?.status(), 409);
    }

    let pending = || async {
        let response = result().send().await?;
        assert_eq!(response.status(), 202);
        assert_eq!(response.headers()["cache-control"], "no-store");
        response.json::<Value>().await
    };
    let working = json!({"kind":"text", "text":"working"});
    let progress = || {
        front
            .client
            .get(front.url(&format!("/v1/sessions/{id}/turns/{FIRST}/progress")))
            .header(GRANT_HEADER, front.grant.expose())
    };
    let live: Value = progress().send().await?.error_for_status()?.json().await?;
    assert_eq!(live["events"], json!([working]));
    let probe: Value = progress()
        .header(PROGRESS_FROM_HEADER, "probe")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(probe, json!({"committed":true, "seq":live["seq"]}));
    let full = result().header(PROGRESS_FROM_HEADER, "1:0").send().await?;
    assert_eq!(full.status(), 202);
    assert!(full.headers().get(PROGRESS_FROM_HEADER).is_none());
    assert_eq!(full.json::<Value>().await?["events"], json!([working]));
    assert_eq!(pending().await?["events"], json!([working]));
    let queued = interleave(FIRST, &front.grant).send().await?;
    assert_eq!(queued.status(), 202);
    assert_eq!(queued.json::<Value>().await?, json!({"queued":true}));

    // Queue acceptance isn't proof of delivery. Poll the original /result
    // until the executor itself reports this client ID, without resubmitting.
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let progress = pending().await?;
            if progress["events"] != json!([working]) {
                assert_eq!(
                    progress["events"],
                    json!([working, {
                        "kind":"interleaved", "content":"follow up", "display_role":"user",
                        "client_ids":[CLIENT_ID]
                    }])
                );
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await??;
    Ok(())
}
