use super::*;
use std::sync::atomic::AtomicUsize;

#[test]
fn names_and_scopes_do_not_collide_with_private_slots() {
    for good in ["xps14", "my.local-laptop_2", &"a".repeat(48)] {
        assert!(valid_device_name(good));
    }
    for bad in [
        "",
        ".",
        "x\r\nInjected",
        "desk/a",
        "tenant::laptop",
        "local",
        "SaNdBoX",
        ":sandbox",
        "runtime",
        "Gateway",
        &"a".repeat(49),
    ] {
        assert!(!valid_device_name(bad), "{bad:?}");
    }
    assert!(valid_mobile_id("session_exec-chat-v1_123_234"));
    for bad in [
        "",
        "session_exec-",
        "session_1",
        "session_exec-../../x",
        "session_exec-*",
        "a::mobile::session_exec-1",
    ] {
        assert!(!valid_mobile_id(bad));
    }
}

#[tokio::test]
async fn only_explicit_upgrades_with_matching_worker_and_account_are_admitted() -> Result<()> {
    let root = tempfile::tempdir()?;
    let signer = TenantGrantSigner::new(SecretString::new("device-test-only"));
    let owner = TenantId::remote("alice")?;
    let count = Arc::new(AtomicUsize::new(0));
    let admitted = count.clone();
    let gateway = ServerlessGateway::start_with_handlers(
        "127.0.0.1:0".parse()?,
        root.path().into(),
        "http://127.0.0.1:1".into(),
        signer.clone(),
        GatewayHandlers {
            account_verifier: Some(Arc::new(|account| {
                Box::pin(async move { TenantId::remote(account) })
            })),
            mobile_device: Some(Arc::new(move |device, mut stream| {
                admitted.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    assert_eq!(device.owner().as_key(), "alice");
                    assert_eq!(device.name(), "desk");
                    assert_eq!(device.directory(), std::path::Path::new("/code"));
                    assert_eq!(device.chat.as_deref(), Some("session_exec-demo"));
                    device.accept(&mut stream).await
                })
            })),
            ..Default::default()
        },
    )
    .await?;
    let addr = gateway.addr();
    let request = |headers: String| async move {
        let mut stream = TcpStream::connect(addr).await?;
        stream
            .write_all(
                format!(
                    "POST {MOBILE_DEVICE_PATH} HTTP/1.1\r\nHost: localhost\r\n{headers}\r\n\r\n"
                )
                .as_bytes(),
            )
            .await?;
        let mut reply = String::new();
        tokio::time::timeout(Duration::from_secs(3), stream.read_to_string(&mut reply)).await??;
        Ok::<_, anyhow::Error>(reply)
    };
    let grant = signer.issue(&owner, "worker", 60);
    let good = format!(
        "Upgrade: {MOBILE_DEVICE_PROTOCOL}\r\nConnection: Upgrade\r\n{GRANT_HEADER}: {}\r\nAuthorization: Bearer alice\r\n{ENV_NAME_HEADER}: desk\r\n{WORKDIR_HEADER}: /code\r\n{MOBILE_SHARE_HEADER}: session_exec-demo",
        grant.expose()
    );
    for bad in [
        good.replace("Bearer alice", "Bearer bob"),
        good.replace("Authorization: Bearer alice\r\n", ""),
        good.replace(grant.expose(), signer.issue(&owner, "openai", 60).expose()),
        good.replace(grant.expose(), signer.issue(&owner, "worker", 0).expose()),
        good.replace(grant.expose(), "invalid"),
        good.replace(MOBILE_DEVICE_PROTOCOL, WORKER_UPGRADE_PROTOCOL),
        good.replace("desk", "sandbox"),
        good.replace("session_exec-demo", "*bad"),
        good.replace(MOBILE_SHARE_HEADER, "x-unused"),
        format!("{good}\r\n{MOBILE_SHARE_HEADER}: *"),
        format!("{good}\r\n{GRANT_HEADER}: {}", grant.expose()),
        format!("{good}\r\n{ENV_NAME_HEADER}: another"),
        format!("{good}\r\n{WORKDIR_HEADER}: /"),
        format!("{good}\r\nTransfer-Encoding: chunked"),
    ] {
        let reply = request(bad).await?;
        assert!(reply.starts_with("HTTP/1.1 4"), "{reply}");
        assert!(!reply.contains(grant.expose()));
    }
    assert_eq!(count.load(Ordering::SeqCst), 0);
    let reply = request(good).await?;
    assert!(reply.starts_with("HTTP/1.1 101"), "{reply}");
    assert!(reply.contains(&format!("Upgrade: {MOBILE_DEVICE_PROTOCOL}\r\n")));
    assert_eq!(count.load(Ordering::SeqCst), 1);
    Ok(())
}
