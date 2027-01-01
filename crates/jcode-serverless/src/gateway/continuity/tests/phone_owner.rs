//! Real TCP and advisory locks in two independent gateway processes. A switch
//! sends new connections to the child without moving the parent's turn.
use super::*;
use std::fs;

mod direct;

const ROOT: &str = "JCODE_TEST_PHONE_OWNER_ROOT";
const VIEW: &str = "x-jcode-continuity-view";
const PEERS: &str = "JCODE_SERVERLESS_PHONE_PEERS";

fn listener_pin(port: u16) -> Result<String> {
    let pid = std::process::id();
    let stat = fs::read_to_string("/proc/self/stat")?;
    let started = stat
        .rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .nth(19)
        .unwrap();
    let tcp = fs::read_to_string("/proc/self/net/tcp")?;
    let inode = tcp
        .lines()
        .find_map(|line| {
            let mut fields = line.split_whitespace();
            (fields.nth(1)? == format!("0100007F:{port:04X}") && fields.nth(1)? == "0A")
                .then(|| fields.nth(5).unwrap())
        })
        .unwrap();
    let fd = fs::read_dir("/proc/self/fd")?
        .flatten()
        .find(|file| {
            fs::read_link(file.path())
                .is_ok_and(|p| p == PathBuf::from(format!("socket:[{inode}]")))
        })
        .unwrap()
        .file_name();
    Ok(format!(
        "{pid}:{started}:{port}:{}:{inode}",
        fd.to_string_lossy()
    ))
}

#[tokio::test]
async fn stop_never_acknowledges_an_unreachable_live_predecessor() -> Result<()> {
    let f = Fixture::start().await?;
    let ctx = TenantContext::remote(
        TenantId::remote("owner")?,
        f._root.path(),
        "unused",
        f.grant("owner", "anthropic"),
    )?;
    let lease = handoff::Lease::acquire(&ctx, ID)?.unwrap();
    let cp = json!({"tenant_id":"owner", "session_id":ID, "prompt":"previous",
        "provider":"anthropic", "unfinished":true, "pending_turn_id":FIRST, "updated_at_unix_s":0});
    ctx.store().replace_scoped(
        format!("sessions/{ID}.checkpoint.json"),
        &serde_json::to_vec(&cp)?,
    )?;
    let stop = || {
        f.client
            .post(f.url(&format!("/v1/sessions/{ID}/turns/{FIRST}/cancel")))
            .header(GRANT_HEADER, f.grant("owner", "anthropic").expose())
    };
    // No enrolled predecessor and no local descriptor. Holding the lock is
    // not the same as delivering a stop signal to its owner.
    assert_eq!(stop().send().await?.status(), 503);
    drop(lease);
    assert_eq!(
        stop()
            .header("x-jcode-phone-local", "1")
            .send()
            .await?
            .status(),
        503
    );
    assert_eq!(stop().send().await?.status(), 202);
    assert_eq!(f.calls.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn live_phone_observes_and_follows_the_exact_draining_turn() -> Result<()> {
    if let Some(root) = jcode_env::var_os(ROOT) {
        return check_from_new_gateway(root.into()).await;
    }
    let f = Fixture::start().await?;
    let pin = listener_pin(f.gateway.addr().port())?;
    let root = f._root.path().to_owned();
    let old = f
        .desktop(FIRST, "follow")
        .header(STREAM_TURN_HEADER, "1")
        .send()
        .await?;
    tokio::time::timeout(Duration::from_secs(3), f.started.notified()).await?;
    drop(old);
    f.client
        .post(f.url("/v1/admin/drain"))
        .header(ADMIN_TOKEN_HEADER, "drain-test")
        .send()
        .await?
        .error_for_status()?;
    let run = tokio::task::spawn_blocking(move || {
        jcode_env::command(std::env::current_exe().unwrap())
            .args(["--exact", "gateway::continuity::tests::phone_owner::live_phone_observes_and_follows_the_exact_draining_turn", "--nocapture"])
            .env(ROOT, root).env(PEERS, pin).env("JCODE_SERVERLESS_RECOVER_INFLIGHT", "off")
            .output()
    }).await??;
    f.finish.notify_one();
    assert!(
        run.status.success() && String::from_utf8_lossy(&run.stdout).contains("1 passed"),
        "{}\n{}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(f.wait_for("ready").await?["revision"], FIRST);
    assert_eq!(f.calls.load(Ordering::SeqCst), 1);
    Ok(())
}

async fn check_from_new_gateway(root: PathBuf) -> Result<()> {
    let signer = TenantGrantSigner::new(SecretString::new("continuity"));
    let front = ServerlessGateway::start(
        "127.0.0.1:0".parse()?,
        root,
        "unused".into(),
        signer.clone(),
    )
    .await?;
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()?;
    let grant = signer.issue(&TenantId::remote("owner")?, "anthropic", 600);
    let session = format!("http://{}/v1/sessions/{ID}", front.addr());
    let url = |turn: &str, action: &str| format!("{session}/turns/{turn}/{action}");
    let get = |turn: &str, action: &str| {
        client
            .get(url(turn, action))
            .header(GRANT_HEADER, grant.expose())
    };
    let observed: Value = client
        .get(format!("{session}/continuity"))
        .header(GRANT_HEADER, grant.expose())
        .header(VIEW, "mobile")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(observed["state"], "active");
    assert_eq!(observed["active_turn_id"], FIRST);
    let rows = &observed["history"]["messages"];
    assert_eq!(rows[1]["content"], "still working");
    assert_eq!(rows[2]["role"], "tool_running");
    assert_eq!(rows[2]["tool"], json!({"id":"check", "name":"read"}));
    assert!(!observed.to_string().contains("private"));
    let detailed: Value = client
        .get(format!("{session}/continuity"))
        .header(GRANT_HEADER, grant.expose())
        .header(VIEW, "mobile")
        .header("x-jcode-phone-tool-intents", "1")
        .header("x-jcode-phone-tool-metrics", "1")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(
        detailed["history"]["messages"][2]["tool"]["input"],
        json!({"intent":"Check the map"})
    );
    assert_eq!(
        detailed["history"]["messages"][3],
        json!({
            "role":"tool_succeeded", "content":"", "tool":{"name":"tool", "id":"other",
                "input":{"output_bytes":"private界".len()*8000}}
        })
    );
    assert!(!detailed.to_string().contains("private"));
    let same: Value = client
        .get(format!("{session}/continuity"))
        .header(GRANT_HEADER, grant.expose())
        .header(VIEW, "mobile")
        .header(
            "x-jcode-continuity-known",
            observed["cursor"].as_str().unwrap(),
        )
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(same.get("history").is_none());
    // A desktop may have its own read bridge. Phone-local and malformed
    // marked reads cannot fall through to that bridge or claim its stream.
    let progress = || get(FIRST, "progress").header(VIEW, "mobile");
    for request in [
        progress().header("x-jcode-phone-local", "1"),
        get(FIRST, "progress").header("x-jcode-phone-local", "1"),
        progress().header("x-jcode-continuity-known", "a".repeat(64)),
        progress().header(TURN_ID_HEADER, SECOND),
        progress().body("unexpected"),
    ] {
        assert_eq!(request.send().await?.status(), 404);
    }
    assert_eq!(
        get(FIRST, "result")
            .header(VIEW, "mobile")
            .send()
            .await?
            .status(),
        404
    );
    assert_eq!(
        get(SECOND, "progress")
            .header(VIEW, "mobile")
            .send()
            .await?
            .status(),
        404
    );
    let other = signer.issue(&TenantId::remote("other")?, "anthropic", 600);
    assert_eq!(
        client
            .get(url(FIRST, "progress"))
            .header(GRANT_HEADER, other.expose())
            .header(VIEW, "mobile")
            .send()
            .await?
            .status(),
        404
    );
    let worker = signer.issue(&TenantId::remote("owner")?, "worker", 600);
    assert_eq!(
        client
            .get(url(FIRST, "progress"))
            .header(VIEW, "mobile")
            .header(GRANT_HEADER, worker.expose())
            .send()
            .await?
            .status(),
        404
    );
    assert_eq!(
        client
            .get(url(FIRST, "progress"))
            .header(VIEW, "mobile")
            .header(GRANT_HEADER, "bad")
            .send()
            .await?
            .status(),
        403
    );
    let before = progress().send().await?;
    assert_eq!(
        before.status(),
        200,
        "the live owner, not the front's empty registry, has progress"
    );
    assert_eq!(before.headers()["cache-control"], "no-store");
    let before: Value = before.json().await?;
    assert!(before["seq"].is_u64());
    assert_eq!(before, json!({"seq":before["seq"], "events":[]}));
    let viewer = signer.issue(&TenantId::remote("owner")?, "openai", 600);
    // An account viewer and the original write slot need not coincide.
    let read = || {
        client
            .get(url(FIRST, "progress"))
            .header(VIEW, "mobile")
            .header(GRANT_HEADER, viewer.expose())
    };
    assert_eq!(read().send().await?.status(), 200);
    for invalid in [viewer.expose(), worker.expose(), other.expose()] {
        let denied = client
            .post(url(FIRST, "interleave"))
            .header(VIEW, "mobile")
            .header(GRANT_HEADER, invalid)
            .json(&json!({"content":"new input", "display_role":"user", "client_id":SECOND}));
        assert_eq!(denied.send().await?.status(), 409);
    }
    let send = |turn: &str| {
        client
            .post(url(turn, "interleave"))
            .header(GRANT_HEADER, grant.expose())
            .json(&json!({"content":"new input", "display_role":"user", "client_id":SECOND}))
    };
    assert_eq!(send(FIRST).send().await?.status(), 409);
    assert_eq!(
        send(THIRD).header(VIEW, "mobile").send().await?.status(),
        409
    );
    assert_eq!(
        send(FIRST).header(VIEW, "mobile").send().await?.status(),
        202
    );
    // A queued reply isn't delivery. Wait for the original executor to inject it.
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let r: Value = read().send().await?.error_for_status()?.json().await?;
            assert!(!r.to_string().contains("new input") && !r.to_string().contains("private"));
            if r["events"].as_array().is_some_and(|e| !e.is_empty()) {
                assert_eq!(
                    r["events"],
                    json!([{"kind":"interleaved","display_role":"user","client_ids":[SECOND]}])
                );
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await??;
    Ok(())
}
