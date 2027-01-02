use super::*;
use jcode_serverless::gateway::{
    CAP_ENV_STATUS_V1, ENV_NAME_HEADER, MOBILE_DEVICE_PATH, MOBILE_DEVICE_PROTOCOL,
    MOBILE_SHARE_HEADER, WORKDIR_HEADER,
};
use uuid::Uuid;

const HEADER: &str = "x-jcode-owner-receipts";
const COMMAND: &str = "printf x >> marker";
const OUTPUT: &str = "original-owner-bash-receipt";
type Link = BufReader<reqwest::Upgraded>;

async fn register(h: &Harness, previous: Option<Uuid>) -> Result<(Link, Uuid)> {
    register_at(h, previous, None).await
}

async fn register_at(
    h: &Harness,
    previous: Option<Uuid>,
    jobs_dir: Option<&str>,
) -> Result<(Link, Uuid)> {
    let offer = previous.map_or_else(|| "v1".to_owned(), |id| format!("v1:{id}"));
    let grant = h.signer.issue(&TenantId::remote(A)?, "worker", 120);
    loop {
        let request = h
            .http
            .post(format!("http://{}{MOBILE_DEVICE_PATH}", h.addr()))
            .bearer_auth(format!("account-{A}"))
            .header(GRANT_HEADER, grant.expose())
            .header("connection", "Upgrade")
            .header("upgrade", MOBILE_DEVICE_PROTOCOL)
            .header(CAPABILITIES_HEADER, CAP_ENV_STATUS_V1)
            .header(ENV_NAME_HEADER, "laptop")
            .header(WORKDIR_HEADER, jobs_dir.unwrap_or("/fixture"))
            .header(MOBILE_SHARE_HEADER, DeviceScope::Owner.as_str())
            .header(HEADER, &offer);
        let response = if jobs_dir.is_some() {
            request.header("x-jcode-owner-jobs", "v1")
        } else {
            request
        }
        .send()
        .await?;
        // The old registration may not have observed EOF yet.
        if previous.is_some() && response.status() == 409 {
            tokio::task::yield_now().await;
            continue;
        }
        assert_eq!(response.status(), 101);
        assert_eq!(
            response.headers().contains_key("x-jcode-owner-jobs"),
            jobs_dir.is_some()
        );
        let epoch = response
            .headers()
            .get(HEADER)
            .context("missing owner epoch")?;
        let epoch = Uuid::parse_str(epoch.to_str()?)?;
        assert_ne!(Some(epoch), previous);
        return Ok((BufReader::new(response.upgrade().await?), epoch));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn real_owner_bash_survives_link_loss_and_finishes_on_its_original_budget() -> Result<()> {
    let _guard = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let mut h = Harness::start().await?;
    // The fixture's normal 15s HTTP limit includes model setup and teardown.
    // Keep it independent of both the 10s claim and 60s command deadlines.
    h.http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(30))
        .build()?;
    let dir = h.root.path().canonicalize()?;
    let cwd = dir.to_str().context("invalid fixture path")?;
    let owner = remote_exec::TestOwner::new(dir.clone())?;
    let (mut first, epoch) = register_at(&h, None, Some(cwd)).await?;
    let steps = vec![
        switch(OWNER_SELECTOR),
        (
            "bash",
            json!({
                "command":"printf x >> starts; while [ ! -e finish ]; do sleep 0.02; done; printf original-status; exit 17",
                "timeout":60000
            }),
        ),
        read(),
    ];
    let link = async {
        // Cut the real HTTP upgrade in both directions once the shell started.
        let (mut relay, worker) = tokio::io::duplex(8192);
        let interrupt = async move {
            tokio::select! {
                result = tokio::io::copy_bidirectional(&mut first, &mut relay) => anyhow::bail!("early disconnect: {result:?}"),
                _ = async { while !std::path::Path::new(cwd).join("starts").exists() { tokio::time::sleep(Duration::from_millis(10)).await; } } => Ok::<_,anyhow::Error>(()),
            }
        };
        tokio::try_join!(owner.serve(worker, A, epoch), interrupt)?;
        let (mut second, fresh) = register_at(&h, Some(epoch), Some(cwd)).await?;
        let (relay, worker) = tokio::io::duplex(8192);
        let mut relay = BufReader::new(relay);
        let bridge = async {
            let mut lookup = String::new();
            second.read_line(&mut lookup).await?;
            assert_eq!(
                serde_json::from_str::<Value>(&lookup)?["type"],
                "receipt_lookup"
            );
            relay.write_all(lookup.as_bytes()).await?;
            // Echo behind the lookup proves the worker claimed the job and
            // has not blocked the connection while waiting for its exit.
            relay
                .write_all(b"{\"type\":\"env_ping\",\"id\":9999999}\n")
                .await?;
            let mut pong = String::new();
            relay.read_line(&mut pong).await?;
            assert_eq!(serde_json::from_str::<Value>(&pong)?["type"], "env_pong");
            tokio::time::sleep(Duration::from_secs(11)).await;
            std::fs::write(dir.join("finish"), b"")?;
            let mut result = String::new();
            timeout(Duration::from_secs(4), relay.read_line(&mut result))
                .await
                .context("worker result missing")??;
            assert_eq!(
                serde_json::from_str::<Value>(&result)?["metadata"]["exit_code"],
                17
            );
            second.write_all(result.as_bytes()).await?;
            tokio::io::copy_bidirectional(&mut second, &mut relay).await?;
            Ok::<_, anyhow::Error>(())
        };
        tokio::try_join!(owner.serve(worker, A, fresh), bridge)?;
        Ok::<_, anyhow::Error>(())
    };
    tokio::select! {
        result = Box::pin(link) => anyhow::bail!("replacement link ended early: {result:?}"),
        result = Box::pin(h.turn(A, NATIVE, true, steps)) => {
            let (_, seen) = result?;
            assert!(seen[2].contains("original-status") && seen[2].contains("Exit code: 17"), "{seen:?}");
            assert!(seen[3].contains("Shared device unavailable. No command was run."), "recovery must not rebind: {seen:?}");
        }
    }
    assert_eq!(std::fs::read(dir.join("starts"))?, b"x");
    assert_eq!(h.guest.opens.load(Ordering::SeqCst), 0);
    Ok(())
}

// Both sockets use the same fake filesystem. Every dispatch appends one byte.
async fn receive(link: &mut Link, marker: &mut String) -> Result<Value> {
    let mut line = String::new();
    ensure!(link.read_line(&mut line).await? > 0, "owner disconnected");
    let frame: Value = serde_json::from_str(&line)?;
    if frame["type"] == "call" {
        assert_eq!(frame["name"], "bash");
        assert_eq!(frame["input"]["command"], COMMAND);
        marker.push('x');
    }
    Ok(frame)
}

#[tokio::test]
async fn stop_retracts_only_the_original_job_before_or_after_claim() -> Result<()> {
    let _guard = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    for claimed in [false, true] {
        let h = Harness::start().await?;
        let (mut original, epoch) = register_at(&h, None, Some("/fixture")).await?;
        h.plan(vec![
            switch(OWNER_SELECTOR),
            ("bash", json!({"command":COMMAND})),
        ]);
        let turn = Uuid::new_v4().to_string();
        let client = async {
            h.request(A, &format!("sessions/{NATIVE}/turn"))
                .header(
                    CAPABILITIES_HEADER,
                    format!("turns.v1,{CAP_ENV_SANDBOX_V1}"),
                )
                .header(TURN_ID_HEADER, &turn)
                .header(STREAM_TURN_HEADER, "1")
                .bearer_auth(format!("account-{A}"))
                .json(&json!({"provider":"anthropic", "prompt":"Test stop"}))
                .send()
                .await?
                .bytes()
                .await?;
            Ok::<_, anyhow::Error>(())
        };
        let owner = async {
            let mut marker = String::new();
            let mut call = receive(&mut original, &mut marker).await?;
            if call["type"] == "env_ping" {
                let pong = json!({"type":"env_pong", "id":call["id"]});
                original.write_all(format!("{pong}\n").as_bytes()).await?;
                call = receive(&mut original, &mut marker).await?;
            }
            assert_eq!(call["type"], "call");
            let id = &call["id"];
            let sid = &call["session_id"];
            drop(original);
            let reconnect = || register_at(&h, Some(epoch), Some("/fixture"));
            let stop = async {
                let response = h
                    .request(A, &format!("sessions/{NATIVE}/turns/{turn}/cancel"))
                    .send()
                    .await?;
                assert_eq!(response.status(), 202);
                Ok::<_, anyhow::Error>(())
            };
            if claimed {
                let (mut new, _) = reconnect().await?;
                assert_eq!(
                    receive(&mut new, &mut marker).await?,
                    json!({"type":"receipt_lookup","id":id,"session_id":sid})
                );
                stop.await?;
                assert_eq!(
                    receive(&mut new, &mut marker).await?,
                    json!({"type":"cancel","id":id})
                );
            } else {
                // Give the gateway the EOF before delivering the separate Stop.
                tokio::time::sleep(Duration::from_millis(100)).await;
                stop.await?;
                let (mut new, _) = reconnect().await?;
                assert_eq!(
                    receive(&mut new, &mut marker).await?,
                    json!({"type":"receipt_cancel","id":id,"session_id":sid})
                );
            }
            assert_eq!(marker, "x");
            Ok::<_, anyhow::Error>(())
        };
        timeout(Duration::from_secs(6), async {
            tokio::try_join!(Box::pin(client), Box::pin(owner))
        })
        .await??;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Recovery {
    Hit,
    Miss,
    Unconfirmed,
    ProtocolError,
    WrongEpoch,
}

#[tokio::test]
async fn lost_owner_bash_reply_recovers_or_reports_uncertainty_without_replay() -> Result<()> {
    let _guard = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    for case in [
        Recovery::Hit,
        Recovery::Miss,
        Recovery::Unconfirmed,
        Recovery::ProtocolError,
        Recovery::WrongEpoch,
    ] {
        timeout(Duration::from_secs(15), Box::pin(exercise(case)))
            .await
            .with_context(|| format!("owner receipt timeout: {case:?}"))??;
    }
    Ok(())
}

async fn exercise(case: Recovery) -> Result<()> {
    let h = Harness::start().await?;
    let (mut original, epoch) = register(&h, None).await?;
    let start = h.plan(vec![
        switch(OWNER_SELECTOR),
        ("bash", json!({"command":COMMAND})),
        list(),
        read(),
    ]);
    let (done, finished) = tokio::sync::oneshot::channel();
    let turn = async {
        let result = h.turn_stream(A, NATIVE, true, 180).await;
        let _ = done.send(());
        result
    };
    let mut marker = String::new();
    let owner = async {
        let call = receive(&mut original, &mut marker).await?;
        assert_eq!(call["type"], "call");
        let id = call["id"].as_u64().context("missing RPC ID")?;
        let session = call["session_id"]
            .as_str()
            .context("missing frame session")?;
        let receipt =
            json!({"type":"result", "id":id, "output":OUTPUT, "metadata":{"exit_code":0}});
        if case == Recovery::Hit {
            // A JSON prefix without the delimiter is not a receipt, even if
            // the bytes happen to parse. Only the second socket can confirm it.
            let partial = json!({"type":"result", "id":id, "output":"not-the-receipt"});
            original
                .get_mut()
                .write_all(partial.to_string().as_bytes())
                .await?;
        } else if case == Recovery::ProtocolError {
            original.get_mut().write_all(b"not-json\n").await?;
        }
        drop(original);

        let previous = if case == Recovery::WrongEpoch {
            Uuid::new_v4()
        } else {
            epoch
        };
        let (mut new, fresh) = register(&h, Some(previous)).await?;
        assert_ne!(fresh, epoch);
        if !matches!(case, Recovery::WrongEpoch | Recovery::ProtocolError) {
            let lookup = receive(&mut new, &mut marker).await?;
            assert_eq!(
                lookup,
                json!({"type":"receipt_lookup", "id":id, "session_id":session})
            );
            let reply = match case {
                Recovery::Hit => receipt,
                Recovery::Unconfirmed => json!({"type":"result", "id":id, "output":"done"}),
                Recovery::Miss => json!({"type":"receipt_miss", "id":id}),
                Recovery::WrongEpoch | Recovery::ProtocolError => unreachable!(),
            };
            new.get_mut()
                .write_all(format!("{reply}\n").as_bytes())
                .await?;
        }
        // Watch the replacement until the turn ends. A miss must settle before
        // the reconnect grace expires, not merely time out as unknown.
        tokio::select! {
            biased;
            extra = receive(&mut new, &mut marker) => {
                anyhow::bail!("unexpected {case:?} frame: {:?}", extra?)
            }
            result = timeout(Duration::from_secs(5), finished) => {
                result.with_context(|| format!("{case:?} did not settle after reconnect"))??;
                Ok::<_, anyhow::Error>(())
            }
        }
    };
    let ((_, body), ()) = tokio::try_join!(Box::pin(turn), Box::pin(owner))?;
    assert_eq!(marker, "x", "{case:?}");
    assert_eq!(h.guest.opens.load(Ordering::SeqCst), 0);
    assert!(
        body.contains("200 OK") && body.contains("done"),
        "{case:?}: {body}"
    );
    assert_eq!(h.driver.serial.load(Ordering::SeqCst), start + 4);
    let seen = h.receipts(start)?;
    if case == Recovery::Hit {
        assert!(seen[2].contains(OUTPUT), "{seen:?}");
        assert!(seen[3].contains("owner:laptop: online"), "{seen:?}");
        assert!(seen[4].contains("unavailable"), "{seen:?}");
    } else {
        assert!(seen[2].contains("outcome unknown"), "{case:?}: {seen:?}");
        assert!(!seen[2].contains(OUTPUT), "{case:?}: {seen:?}");
    }
    Ok(())
}
