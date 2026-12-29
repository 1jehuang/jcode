use super::*;
use jcode_provider_core::recovery::{TurnStop, turn_stop};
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
    let offer = previous.map_or_else(|| "v1".to_owned(), |id| format!("v1:{id}"));
    let grant = h.signer.issue(&TenantId::remote(A)?, "worker", 120);
    loop {
        let response = h
            .http
            .post(format!("http://{}{MOBILE_DEVICE_PATH}", h.addr()))
            .bearer_auth(format!("account-{A}"))
            .header(GRANT_HEADER, grant.expose())
            .header("connection", "Upgrade")
            .header("upgrade", MOBILE_DEVICE_PROTOCOL)
            .header(CAPABILITIES_HEADER, CAP_ENV_STATUS_V1)
            .header(ENV_NAME_HEADER, "laptop")
            .header(WORKDIR_HEADER, "/fixture")
            .header(MOBILE_SHARE_HEADER, DeviceScope::Owner.as_str())
            .header(HEADER, &offer)
            .send()
            .await?;
        // The old registration may not have observed EOF yet.
        if previous.is_some() && response.status() == 409 {
            tokio::task::yield_now().await;
            continue;
        }
        assert_eq!(response.status(), 101);
        let epoch = response
            .headers()
            .get(HEADER)
            .context("missing owner epoch")?;
        let epoch = Uuid::parse_str(epoch.to_str()?)?;
        assert_ne!(Some(epoch), previous);
        return Ok((BufReader::new(response.upgrade().await?), epoch));
    }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Recovery {
    Hit,
    Miss,
    Unconfirmed,
    ProtocolError,
    WrongEpoch,
}

#[tokio::test]
async fn lost_owner_bash_reply_requires_the_original_receipt_and_never_replays() -> Result<()> {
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
    if case == Recovery::Hit {
        assert!(body.contains("200 OK") && body.contains("done"), "{body}");
        let seen = h.receipts(start)?;
        assert!(seen[2].contains(OUTPUT), "{seen:?}");
        assert!(seen[3].contains("owner:laptop: online"), "{seen:?}");
        assert!(seen[4].contains("unavailable"), "{seen:?}");
    } else {
        assert!(body.contains("409 Conflict"), "{case:?}: {body}");
        assert_eq!(
            turn_stop(&body),
            Some(TurnStop::Unknown),
            "{case:?}: {body}"
        );
        assert_eq!(h.driver.serial.load(Ordering::SeqCst), start + 2);
    }
    Ok(())
}
