use super::*;
use crate::tool::remote_exec::mobile_device::defer_owner_handoff;
use jcode_serverless::gateway::{
    CAP_ENV_STATUS_V1, ENV_NAME_HEADER, MOBILE_DEVICE_PATH, MOBILE_DEVICE_PROTOCOL,
    MOBILE_SHARE_HEADER, WORKDIR_HEADER,
};
use tokio::net::TcpStream;

const ADMIN: &str = "owner-drain-test-only";

async fn register(h: &Harness) -> Result<BufReader<TcpStream>> {
    let grant = h.signer.issue(&TenantId::remote(A)?, "worker", 120);
    let mut stream = TcpStream::connect(h.addr()).await?;
    let request = format!(
        "POST {MOBILE_DEVICE_PATH} HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\n\
         Upgrade: {MOBILE_DEVICE_PROTOCOL}\r\n{GRANT_HEADER}: {}\r\nAuthorization: Bearer account-{A}\r\n\
         {CAPABILITIES_HEADER}: {CAP_ENV_STATUS_V1}\r\n{ENV_NAME_HEADER}: laptop\r\n\
         {WORKDIR_HEADER}: /fixture\r\n{MOBILE_SHARE_HEADER}: {}\r\n\
         x-jcode-owner-receipts: v1\r\nx-jcode-owner-drain: v1\r\n\r\n",
        grant.expose(),
        DeviceScope::Owner.as_str(),
    );
    stream.write_all(request.as_bytes()).await?;
    let mut owner = BufReader::new(stream);
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        ensure!(
            owner.read_line(&mut headers).await? > 0,
            "truncated upgrade"
        );
    }
    assert!(headers.starts_with("HTTP/1.1 101 "));
    assert!(
        headers
            .lines()
            .any(|line| line == "x-jcode-owner-drain: v1")
    );
    let epoch = headers
        .lines()
        .find_map(|line| line.strip_prefix("x-jcode-owner-receipts: "))
        .context("missing owner epoch")?;
    uuid::Uuid::parse_str(epoch)?;
    Ok(owner)
}

#[tokio::test]
async fn drain_keeps_an_unselected_owner_until_the_verified_native_turn_ends() -> Result<()> {
    let _guard = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let h = {
        let _admin = jcode_env::EnvVarGuard::set("JCODE_ADMIN_TOKEN", ADMIN);
        Harness::start().await?
    };
    let mut owner = timeout(Duration::from_secs(4), register(&h)).await??;
    let scope = TenantId::remote(A)?.session_key(NATIVE);
    let sibling = TenantId::remote(A)?.session_key("session_otter_1770000000000_00aabbccdeeff098");
    let foreign = TenantId::remote(B)?.session_key(NATIVE);
    assert!(!defer_owner_handoff(&scope));

    // Wait observes the live registration without selecting or pinning it.
    let gate = Arc::new(tokio::sync::Barrier::new(2));
    *h.driver.before_list.lock().unwrap() = Some(gate.clone());
    let turn = h.turn(A, NATIVE, true, vec![wait(OWNER_SELECTOR), list(), read()]);
    let drain = async {
        gate.wait().await;
        assert!(defer_owner_handoff(&scope));
        assert!(!defer_owner_handoff(&sibling));
        assert!(!defer_owner_handoff(&foreign));
        let reply: Value = h
            .http
            .post(format!("http://{}/v1/admin/drain", h.addr()))
            .header("x-jcode-admin-token", ADMIN)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        assert_eq!(reply["draining"], true);
        let mut line = String::new();
        owner.read_line(&mut line).await?;
        assert_eq!(
            serde_json::from_str::<Value>(&line)?,
            json!({"type":"device_drain", "draining":true})
        );
        // A negotiated owner polls every second. Neither EOF nor work may
        // arrive across two more retirement checks, even with no selection.
        assert!(
            timeout(Duration::from_millis(2300), owner.fill_buf())
                .await
                .is_err(),
            "unselected owner closed or received work while the turn was paused"
        );
        assert!(defer_owner_handoff(&scope));
        gate.wait().await;
        Ok::<_, anyhow::Error>(())
    };
    let ((_, seen), ()) = timeout(Duration::from_secs(12), async {
        tokio::try_join!(turn, drain)
    })
    .await??;
    assert!(seen[1].contains("owner:laptop is online"), "{seen:?}");
    assert!(seen[2].contains("owner:laptop: online"), "{seen:?}");
    assert!(!seen[2].contains("owner:laptop (active)"), "{seen:?}");
    assert!(seen[3].contains("not run"), "{seen:?}");
    assert_eq!(h.guest.opens.load(Ordering::SeqCst), 0);
    assert!(!defer_owner_handoff(&scope));
    let remaining = timeout(Duration::from_secs(4), owner.fill_buf())
        .await
        .context("owner did not retire after the turn")??;
    assert!(remaining.is_empty(), "unexpected work on unselected owner");
    Ok(())
}
