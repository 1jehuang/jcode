//! Real TCP requests, tenant files, cancellation registry and turn leases.
//! The fixture substitutes only account/relay checks and inference.
use super::*;
use std::fs;
use tokio::time::{sleep, timeout};

impl Fixture {
    fn enqueue(&self, turn: &str, text: &str) -> RequestBuilder {
        self.client
            .post(self.url(inbox::PATH))
            // Like the first phone read, a verified viewer may use a different
            // hosted login. The executor must still use the checkpoint's slot.
            .header(GRANT_HEADER, self.grant("owner", "openai").expose())
            .header(CAPABILITIES_HEADER, CAP_NATIVE_INBOX_V1)
            .header(TURN_ID_HEADER, turn)
            .bearer_auth("owner")
            .json(&json!({"session_id":ID,"content":text}))
    }

    fn status(&self, turn: &str, tenant: &str) -> RequestBuilder {
        self.client
            .get(self.url(&format!("/v1/sessions/{ID}/inbox/{turn}")))
            .header(GRANT_HEADER, self.grant(tenant, "anthropic").expose())
            .header("x-jcode-continuity-view", "mobile")
    }

    async fn receipt(&self, turn: &str, expected: &str) -> Result<()> {
        timeout(Duration::from_secs(5), async {
            loop {
                let reply = self
                    .status(turn, "owner")
                    .send()
                    .await?
                    .error_for_status()?;
                assert_eq!(reply.headers()["cache-control"], "no-store");
                let value: Value = reply.json().await?;
                if value["state"] == expected {
                    assert_eq!(
                        value,
                        json!({"session_id":ID,"turn_id":turn,"tenant_id":"owner","state":expected})
                    );
                    return Ok(());
                }
                sleep(Duration::from_millis(15)).await;
            }
        })
        .await?
    }

    async fn sibling(&self) -> Result<ServerlessGateway> {
        ServerlessGateway::start_with_handlers(
            "127.0.0.1:0".parse()?,
            self._root.path().into(),
            "unused".into(),
            self.signer.clone(),
            self.handlers.clone(),
        )
        .await
    }
    fn tenant_root(&self) -> PathBuf {
        self._root.path().join("tenants/owner")
    }

    async fn wait_for_commit_on_disk(&self, turn: &str) -> Result<()> {
        let path = self
            .tenant_root()
            .join(format!("sessions/{ID}.checkpoint.json"));
        timeout(Duration::from_secs(5), async {
            loop {
                let cp: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                if cp["continuity"]["turn_id"] == turn && cp["continuity"]["outcome"] == "committed"
                {
                    break;
                }
                sleep(Duration::from_millis(15)).await;
            }
        })
        .await?;
        Ok(())
    }
}

#[tokio::test]
async fn accepts_two_while_busy_finishes_in_order_after_send_socket_closes() -> Result<()> {
    let f = Fixture::start().await?;
    let stream = f
        .desktop(FIRST, "pause")
        .header(STREAM_TURN_HEADER, "1")
        .send()
        .await?
        .error_for_status()?;
    timeout(Duration::from_secs(3), f.started.notified()).await?;
    let first = f.enqueue(SECOND, "phone").send().await?;
    assert_eq!(first.status(), 202);
    assert_eq!(
        first.json::<Value>().await?,
        json!({"session_id":ID,"tenant_id":"owner","turn_id":SECOND,"state":"queued"})
    );
    // Booting an overlapping generation must not adopt a live worker. Enqueue
    // there too: neither the turn nor the queue can be process-local.
    let other = f.sibling().await?;
    let mut second = f.enqueue(THIRD, "next").build()?;
    second
        .url_mut()
        .set_port(Some(other.addr().port()))
        .unwrap();
    assert_eq!(f.client.execute(second).await?.status(), 202);
    f.receipt(SECOND, "queued").await?;
    f.receipt(THIRD, "queued").await?;
    let queue = f.tenant_root().join("native-inbox");
    let payload = queue.join(ID).join(format!("{SECOND}.prompt"));
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&payload)?)?,
        json!({"session_id": ID, "content": "phone"})
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 1);
    // From this point to the third commit there is no phone traffic, not
    // even a receipt GET. The client can sleep while the queue drains.
    drop(stream);
    f.finish.notify_one();
    f.wait_for_commit_on_disk(THIRD).await?;
    f.receipt(SECOND, "committed").await?;
    f.receipt(THIRD, "committed").await?;
    assert!(!payload.exists());
    let view = f.wait_for("ready").await?;
    assert_eq!(view["revision"], THIRD);
    assert_eq!(view["provider"], "anthropic");
    assert_eq!(view["history"]["messages"][2]["content"], "phone");
    assert_eq!(view["history"]["messages"][4]["content"], "next");
    assert_eq!(f.calls.load(Ordering::SeqCst), 3);
    Ok(())
}

#[tokio::test]
async fn duplicate_or_lost_ack_reconciles_by_id_without_replaying() -> Result<()> {
    let f = Fixture::start().await?;
    f.desktop(FIRST, "hello").send().await?.error_for_status()?;
    let mut socket = TcpStream::connect(f.gateway.addr()).await?;
    let data = json!({"session_id":ID,"content":"pause"}).to_string();
    let grant = f.grant("owner", "anthropic");
    socket.write_all(format!("POST {} HTTP/1.1\r\nHost: test\r\nAuthorization: Bearer owner\r\n{GRANT_HEADER}: {}\r\n{TURN_ID_HEADER}: {SECOND}\r\n{CAPABILITIES_HEADER}: {CAP_NATIVE_INBOX_V1}\r\nContent-Length: {}\r\n\r\n{data}",inbox::PATH,grant.expose(),data.len()).as_bytes()).await?;
    socket.shutdown().await?;
    drop(socket);
    timeout(Duration::from_secs(4), f.started.notified()).await?;
    f.receipt(SECOND, "running").await?;
    assert_eq!(f.enqueue(SECOND, "pause").send().await?.status(), 202);
    assert_eq!(f.enqueue(SECOND, "different").send().await?.status(), 409);
    assert_eq!(f.status(SECOND, "other").send().await?.status(), 404);
    assert_eq!(f.status(THIRD, "owner").send().await?.status(), 404);
    f.finish.notify_one();
    f.receipt(SECOND, "committed").await?;
    let duplicate = f.enqueue(SECOND, "pause").send().await?;
    assert_eq!(duplicate.status(), 202);
    assert_eq!(duplicate.json::<Value>().await?["state"], "committed");
    assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    Ok(())
}

#[tokio::test]
async fn enforce_identity_and_input_scope_before_writing() -> Result<()> {
    let f = Fixture::start().await?;
    let health: Value = f.client.get(f.url("/health")).send().await?.json().await?;
    assert!(
        health["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!(CAP_NATIVE_INBOX_V1))
    );
    assert_eq!(f.enqueue(SECOND, "test").send().await?.status(), 404);
    f.desktop(FIRST, "hello").send().await?.error_for_status()?;
    for (owner, provider, account, code) in [
        ("other", "anthropic", "owner", 403),
        ("owner", "worker", "owner", 403),
        ("other", "anthropic", "other", 404),
    ] {
        let resp = f
            .client
            .post(f.url(inbox::PATH))
            .header(GRANT_HEADER, f.grant(owner, provider).expose())
            .header(TURN_ID_HEADER, SECOND)
            .header(CAPABILITIES_HEADER, CAP_NATIVE_INBOX_V1)
            .bearer_auth(account)
            .json(&json!({"session_id":ID,"content":"test"}))
            .send()
            .await?;
        assert_eq!(resp.status(), code);
    }
    for body in [
        json!({"session_id":ID,"content":"test","revision":FIRST}),
        json!({"session_id":ID,"content":"test","history":[]}),
        json!({"session_id":ID,"content":"test","provider":"anthropic"}),
        json!({"session_id":ID,"content":""}),
        json!({"session_id":ID,"content":"test","images":[["x","invalid"]]}),
        json!({"session_id":"session_exec-123","content":"test"}),
    ] {
        assert_eq!(
            f.enqueue(SECOND, "test").json(&body).send().await?.status(),
            400
        );
    }
    assert_eq!(f.enqueue(FIRST, "duplicate").send().await?.status(), 409);
    assert!(
        !f.tenant_root()
            .join(format!("native-inbox/{ID}.json"))
            .exists()
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn lost_tool_receipt_never_releases_the_next_queued_turn() -> Result<()> {
    let f = Fixture::start().await?;
    let stream = f
        .desktop(FIRST, "pause")
        .header(STREAM_TURN_HEADER, "1")
        .send()
        .await?
        .error_for_status()?;
    timeout(Duration::from_secs(3), f.started.notified()).await?;
    assert_eq!(f.enqueue(SECOND, "lost").send().await?.status(), 202);
    assert_eq!(f.enqueue(THIRD, "never send").send().await?.status(), 202);
    drop(stream);
    f.finish.notify_one();
    f.receipt(SECOND, "failed").await?;
    f.receipt(THIRD, "blocked").await?;
    let view = f.wait_for("blocked").await?;
    assert_eq!(view["reason"], "unknown_outcome");
    assert_eq!(
        f.enqueue(&uuid::Uuid::new_v4().to_string(), "new")
            .send()
            .await?
            .status(),
        409
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    Ok(())
}

/// Drop the entire listener, HTTP tasks, in-memory permissions and dispatcher.
/// The next generation receives only the private tenant volume and its normal
/// configuration. A staged message may start, a dispatched one must not.
#[test]
fn restart_recovers_unclaimed_input_but_never_an_interrupted_attempt() -> Result<()> {
    let runtime = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    };
    for (started, stale) in [(false, false), (false, true), (true, false)] {
        let mut f = runtime().block_on(async {
            let f = Fixture::start().await?;
            f.desktop(FIRST, "hello").send().await?.error_for_status()?;
            let lock = fs::File::open(f.tenant_root().join(format!("handoffs/{ID}.lock")))?;
            if !started {
                lock.try_lock()?;
            }
            let text = if started { "pause" } else { "cold" };
            assert_eq!(f.enqueue(SECOND, text).send().await?.status(), 202);
            if started {
                timeout(Duration::from_secs(3), f.started.notified()).await?;
            } else {
                let path = f.tenant_root().join(format!("native-inbox/{ID}.json"));
                timeout(Duration::from_secs(3), async {
                    loop {
                        let value: Value =
                            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                        if value["queue"][0]["cleared_at"].as_u64().is_some() {
                            break;
                        }
                        sleep(Duration::from_millis(5)).await;
                    }
                })
                .await?;
            }
            assert_eq!(f.calls.load(Ordering::SeqCst), if started { 2 } else { 1 });
            Ok::<_, anyhow::Error>(f)
        })?;
        if stale {
            // Simulate a downtime beyond the freshness window. The old
            // account bearer is never persisted for an unattended renewal.
            let path = f.tenant_root().join(format!("native-inbox/{ID}.json"));
            let mut manifest: Value = serde_json::from_slice(&fs::read(&path)?)?;
            manifest["queue"][0]["cleared_at"] = json!(1);
            fs::write(path, serde_json::to_vec(&manifest)?)?;
        }
        runtime().block_on(async {
            f.gateway = f.sibling().await?;
            f.receipt(
                SECOND,
                if started {
                    "failed"
                } else if stale {
                    "blocked"
                } else {
                    "committed"
                },
            )
            .await?;
            let second_generation = f.sibling().await?;
            assert_eq!(f.calls.load(Ordering::SeqCst), if stale { 1 } else { 2 });
            if !started {
                assert_eq!(
                    f.wait_for("ready").await?["revision"],
                    if stale { FIRST } else { SECOND }
                );
            }
            drop(second_generation);
            Ok::<_, anyhow::Error>(())
        })?;
    }
    Ok(())
}

#[tokio::test]
async fn relay_clearance_does_not_survive_waiting_for_the_owner() -> Result<()> {
    static CHECKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let mut f = Fixture::start().await?;
    f.handlers.inbox_check = Some(|_, _| Ok(CHECKS.fetch_add(1, Ordering::SeqCst) == 0));
    f.gateway = f.sibling().await?;
    let stream = f
        .desktop(FIRST, "pause")
        .header(STREAM_TURN_HEADER, "1")
        .send()
        .await?
        .error_for_status()?;
    timeout(Duration::from_secs(3), f.started.notified()).await?;
    assert_eq!(f.enqueue(SECOND, "check again").send().await?.status(), 202);
    let path = f.tenant_root().join(format!("native-inbox/{ID}.json"));
    timeout(Duration::from_secs(3), async {
        loop {
            let value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            if value["queue"][0]["cleared_at"].as_u64().is_some() {
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    f.receipt(SECOND, "queued").await?;
    drop(stream);
    f.finish.notify_one();
    f.receipt(SECOND, "blocked").await?;
    assert_eq!(CHECKS.load(Ordering::SeqCst), 2);
    assert_eq!(f.wait_for("ready").await?["revision"], FIRST);
    assert_eq!(f.calls.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn no_background_authority_after_a_relay_refusal() -> Result<()> {
    let mut f = Fixture::start().await?;
    f.desktop(FIRST, "hello").send().await?.error_for_status()?;
    f.handlers.inbox_check = Some(|_, _| Ok(false));
    f.gateway = f.sibling().await?;
    assert_eq!(
        f.enqueue(SECOND, "not entitled").send().await?.status(),
        202
    );
    f.receipt(SECOND, "blocked").await?;
    assert_eq!(f.wait_for("ready").await?["revision"], FIRST);
    assert_eq!(f.calls.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn damaged_payload_cannot_run_or_strand_the_session() -> Result<()> {
    let f = Fixture::start().await?;
    f.desktop(FIRST, "hello").send().await?.error_for_status()?;
    assert_eq!(f.enqueue(SECOND, "pause").send().await?.status(), 202);
    timeout(Duration::from_secs(3), f.started.notified()).await?;
    assert_eq!(f.enqueue(THIRD, "original").send().await?.status(), 202);
    let next = uuid::Uuid::new_v4().to_string();
    assert_eq!(f.enqueue(&next, "dependent").send().await?.status(), 202);
    let payload = f
        .tenant_root()
        .join(format!("native-inbox/{ID}/{THIRD}.prompt"));
    let different = String::from_utf8(fs::read(&payload)?)?.replace("original", "modified");
    fs::write(&payload, different)?;
    f.finish.notify_one();
    f.receipt(SECOND, "committed").await?;
    f.receipt(THIRD, "failed").await?;
    f.receipt(&next, "blocked").await?;
    assert!(!payload.exists());
    assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    let fresh = uuid::Uuid::new_v4().to_string();
    assert_eq!(f.enqueue(&fresh, "new input").send().await?.status(), 202);
    f.receipt(&fresh, "committed").await?;
    assert_eq!(f.calls.load(Ordering::SeqCst), 3);
    Ok(())
}

#[tokio::test]
async fn pending_relay_is_rechecked_without_another_mobile_request() -> Result<()> {
    static CHECKS: AtomicUsize = AtomicUsize::new(0);
    let mut f = Fixture::start().await?;
    f.desktop(FIRST, "hello").send().await?.error_for_status()?;
    f.handlers.inbox_check = Some(|_, _| {
        ensure!(
            CHECKS.fetch_add(1, Ordering::SeqCst) != 0,
            "delivery pending"
        );
        Ok(true)
    });
    f.gateway = f.sibling().await?;
    assert_eq!(f.enqueue(SECOND, "pause").send().await?.status(), 202);
    assert_eq!(f.calls.load(Ordering::SeqCst), 1);
    timeout(Duration::from_secs(4), f.started.notified()).await?;
    assert!(CHECKS.load(Ordering::SeqCst) >= 2);
    f.finish.notify_one();
    f.receipt(SECOND, "committed").await?;
    assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    Ok(())
}

#[tokio::test]
async fn bounded_queue_keeps_the_original_ids_when_full() -> Result<()> {
    let f = Fixture::start().await?;
    let stream = f
        .desktop(FIRST, "pause")
        .header(STREAM_TURN_HEADER, "1")
        .send()
        .await?
        .error_for_status()?;
    timeout(Duration::from_secs(3), f.started.notified()).await?;
    let ids: Vec<_> = (0..8).map(|_| uuid::Uuid::new_v4().to_string()).collect();
    for id in &ids {
        assert_eq!(f.enqueue(id, "same").send().await?.status(), 202);
    }
    assert_eq!(f.enqueue(SECOND, "overflow").send().await?.status(), 429);
    assert_eq!(f.enqueue(&ids[0], "same").send().await?.status(), 202);
    assert_eq!(f.calls.load(Ordering::SeqCst), 1);
    drop(stream);
    f.finish.notify_one();
    f.receipt(&ids[7], "committed").await?;
    assert_eq!(f.calls.load(Ordering::SeqCst), 9);
    Ok(())
}

/// Run the real phone transport against this gateway. The process must exit
/// before the previous reply finishes. Nothing can poll or submit for it.
#[tokio::test]
#[ignore = "requires JCODE_INBOX_CLIENT pointing to the jcode-mobile-core lib test binary"]
async fn paired_mobile_process() -> Result<()> {
    let f = Fixture::start().await?;
    let stream = f
        .desktop(FIRST, "pause")
        .header(STREAM_TURN_HEADER, "1")
        .send()
        .await?
        .error_for_status()?;
    timeout(Duration::from_secs(3), f.started.notified()).await?;
    let mut client = tokio::process::Command::new(jcode_env::var_os("JCODE_INBOX_CLIENT").unwrap());
    client
        .kill_on_drop(true)
        .env_clear()
        .env("HOME", f._root.path())
        .env("JCODE_TEST_SESSION", "1")
        .env("JCODE_INBOX_SESSION", ID)
        .env("JCODE_INBOX_PORT", f.gateway.addr().port().to_string())
        .args([
            "--exact",
            "execution::continuity::tests::http::inbox::paired_gateway",
            "--ignored",
            "--nocapture",
        ]);
    let output = timeout(Duration::from_secs(15), client.output()).await??;
    assert!(output.status.success(), "{:?}", output);
    let stdout = String::from_utf8(output.stdout)?;
    let turns: Vec<_> = stdout
        .lines()
        .filter_map(|line| line.strip_prefix("ACCEPTED:"))
        .collect();
    assert_eq!(turns.len(), 2, "{stdout}");
    assert_ne!(turns[0], turns[1]);
    assert_eq!(f.calls.load(Ordering::SeqCst), 1);
    drop(stream);
    f.finish.notify_one();
    f.wait_for_commit_on_disk(turns[1]).await?;
    f.receipt(turns[1], "committed").await?;
    f.receipt(turns[0], "committed").await?;
    assert_eq!(f.wait_for("ready").await?["revision"], turns[1]);
    assert_eq!(f.calls.load(Ordering::SeqCst), 3);
    Ok(())
}
