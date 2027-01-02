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
                    assert_eq!(device.supports_status(), device.is_owner_device());
                    assert_eq!(device.uses_form_v1(), device.is_owner_device());
                    assert_eq!(device.directory(), std::path::Path::new("/code"));
                    assert!(
                        matches!(device.scope, DeviceScope::Owner)
                            || device.scope == DeviceScope::Chat("session_exec-demo".into())
                    );
                    device.accept(&mut stream).await?;
                    if device.uses_form_v1() {
                        assert!(stream.nodelay()?);
                    }
                    Ok(())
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
    let enrolled = format!(
        "{}\r\n{CAPABILITIES_HEADER}: {CAP_ENV_STATUS_V1}, {CAP_WORKER_WIRE_V1}",
        good.replace("session_exec-demo", "@owner-v1")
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
        enrolled.replace("Bearer alice", "Bearer bob"),
        enrolled.replace(
            grant.expose(),
            signer
                .issue(&TenantId::remote("alice2")?, "worker", 60)
                .expose(),
        ),
        enrolled.replace(
            grant.expose(),
            signer.issue(&owner, "anthropic", 60).expose(),
        ),
        enrolled.replace("@owner-v1", "@owner-v2"),
        enrolled.replace("@owner-v1", "@owner-v1, *"),
        format!("{enrolled}\r\nAuthorization: Bearer alice"),
        format!("{enrolled}\r\n{MOBILE_SHARE_HEADER}: *"),
        format!("{enrolled}\r\n{CAPABILITIES_HEADER}: {CAP_ENV_STATUS_V1}"),
        format!("{enrolled}\r\nx-jcode-owner-receipts: v1:broken"),
        format!("{enrolled}\r\nx-jcode-owner-receipts: v1\r\nx-jcode-owner-receipts: v1"),
        format!("{enrolled}\r\nx-jcode-device-lease: v1\r\nx-jcode-device-lease: v1"),
        format!("{enrolled}\r\nx-jcode-device-lease: v2"),
        format!("{enrolled}\r\nx-jcode-owner-jobs: v1"),
        format!("{good}\r\nx-jcode-owner-drain: v1"),
        format!("{enrolled}\r\nx-jcode-owner-drain: v1"),
        format!("{enrolled}\r\nx-jcode-owner-receipts: v1\r\nx-jcode-owner-drain: v2"),
        format!(
            "{enrolled}\r\nx-jcode-owner-receipts: v1\r\nx-jcode-owner-drain: v1\r\nx-jcode-owner-drain: v1"
        ),
        format!("{enrolled}\r\nx-jcode-owner-receipts: v1\r\nx-jcode-owner-jobs: v2"),
        format!(
            "{enrolled}\r\nx-jcode-owner-receipts: v1\r\nx-jcode-owner-jobs: v1\r\nx-jcode-owner-jobs: v1"
        ),
        format!("{good}\r\nx-jcode-owner-receipts: v1"),
        format!("{good}\r\n{MOBILE_SHARE_HEADER}: @owner-v1"),
    ] {
        let reply = request(bad).await?;
        assert!(reply.starts_with("HTTP/1.1 4"), "{reply}");
        assert!(!reply.contains(grant.expose()));
    }
    assert_eq!(count.load(Ordering::SeqCst), 0);
    let reply = request(good).await?;
    assert!(reply.starts_with("HTTP/1.1 101"), "{reply}");
    assert!(reply.contains(&format!("Upgrade: {MOBILE_DEVICE_PROTOCOL}\r\n")));
    assert!(!reply.contains("X-Jcode-Worker-Wire"));
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let reply = request(enrolled.clone()).await?;
    assert!(reply.starts_with("HTTP/1.1 101"), "{reply}");
    assert!(reply.contains("\r\nX-Jcode-Worker-Wire: form.v1\r\n"));
    assert_eq!(count.load(Ordering::SeqCst), 2);
    assert!(!reply.contains(MobileDevice::RECEIPT_HEADER));
    assert!(!reply.contains(DeviceLease::HEADER));
    let reply = request(format!("{enrolled}\r\nx-jcode-device-lease: v1")).await?;
    assert!(reply.contains("\r\nx-jcode-device-lease: v1\r\n"));
    assert!(!reply.contains(MobileDevice::JOB_HEADER));
    let jobs = request(format!(
        "{enrolled}\r\nx-jcode-owner-receipts: v1\r\nx-jcode-owner-jobs: v1"
    ))
    .await?;
    assert!(jobs.contains("\r\nx-jcode-owner-jobs: v1\r\n"));
    assert!(!jobs.contains(DeviceLease::HEADER));
    assert!(!jobs.contains(MobileDevice::DRAIN_HEADER));
    let roll = request(format!(
        "{enrolled}\r\nx-jcode-owner-receipts: v1\r\nx-jcode-owner-drain: v1"
    ))
    .await?;
    assert!(roll.starts_with("HTTP/1.1 101"));
    assert_eq!(roll.matches("\r\nx-jcode-owner-drain: v1\r\n").count(), 1);
    let mut offer = "v1".to_owned();
    for _ in 0..2 {
        let response = request(format!("{enrolled}\r\nx-jcode-owner-receipts: {offer}")).await?;
        assert!(!response.contains(MobileDevice::JOB_HEADER));
        let nonce = response
            .lines()
            .find_map(|line| line.strip_prefix("x-jcode-owner-receipts: "))
            .unwrap();
        assert_eq!(Uuid::parse_str(nonce)?.get_version_num(), 4);
        assert_ne!(offer, format!("v1:{nonce}"));
        offer = format!("v1:{nonce}");
    }
    Ok(())
}

#[tokio::test]
async fn changed_owner_revokes_the_existing_socket_instead_of_registering_a_replacement()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let signer = TenantGrantSigner::new(SecretString::new("device-only"));
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let release = Arc::new(tokio::sync::Notify::new());
    let wait = release.clone();
    let gateway = ServerlessGateway::start_with_handlers(
        "127.0.0.1:0".parse()?,
        root.path().into(),
        "http://127.0.0.1:1".into(),
        signer.clone(),
        GatewayHandlers {
            account_verifier: Some(Arc::new(move |token| {
                assert_eq!(token, "device-only-bearer");
                let idx = seen.fetch_add(1, Ordering::SeqCst);
                let wait = wait.clone();
                Box::pin(async move {
                    if idx == 0 {
                        return TenantId::remote("alice");
                    }
                    wait.notified().await;
                    TenantId::remote("bob")
                })
            })),
            mobile_device: Some(Arc::new(|device, mut stream| {
                Box::pin(async move {
                    device.accept(&mut stream).await?;
                    std::future::pending().await
                })
            })),
            ..Default::default()
        },
    )
    .await?;
    let grant = signer.issue(&TenantId::remote("alice")?, "worker", 60);
    let mut stream = BufReader::new(TcpStream::connect(gateway.addr()).await?);
    stream.get_mut().write_all(format!("POST {MOBILE_DEVICE_PATH} HTTP/1.1\r\nHost: localhost\r\nUpgrade: {MOBILE_DEVICE_PROTOCOL}\r\nConnection: Upgrade\r\n{GRANT_HEADER}: {}\r\nAuthorization: Bearer device-only-bearer\r\n{ENV_NAME_HEADER}: desk\r\n{WORKDIR_HEADER}: /code\r\n{MOBILE_SHARE_HEADER}: @owner-v1\r\nx-jcode-device-lease: v1\r\n\r\n", grant.expose()).as_bytes()).await?;
    tokio::time::timeout(Duration::from_secs(3), async {
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            assert_ne!(stream.read_line(&mut head).await?, 0);
        }
        assert!(head.starts_with("HTTP/1.1 101"));
        assert!(head.contains("x-jcode-device-lease: v1"));
        release.notify_one();
        assert_eq!(stream.read(&mut [0u8; 1]).await?, 0);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        Ok::<_, anyhow::Error>(())
    })
    .await?
}

#[test]
fn owner_admission_needs_live_independent_device_and_turn_proofs() -> Result<()> {
    let root = tempfile::tempdir()?;
    let context = |id: &str| {
        TenantContext::remote(
            TenantId::remote(id)?,
            root.path(),
            "http://127.0.0.1:1",
            SecretString::new("test"),
        )
    };
    let device = |scope, ttl| MobileDevice {
        owner: TenantId::remote("alice").unwrap(),
        scope,
        name: "laptop".into(),
        directory: "/work".into(),
        status: false,
        form_v1: false,
        receipts: None,
        lease: DeviceLease::new(SystemTime::now() + Duration::from_secs(ttl), false),
        draining: Default::default(),
    };
    let alice = context("alice")?;
    let bob = context("alice2")?;
    let first = Arc::new(SecretString::new("same-login"));
    let second = Arc::new(SecretString::new("same-login"));
    let expires = now_unix_s() + 120;
    let turn = MobileWorkspace::native(&alice, "same_session", &first, expires);
    let next = MobileWorkspace::native(&alice, "same_session", &second, expires);
    let foreign = MobileWorkspace::native(&bob, "same_session", &second, expires);
    let expired = MobileWorkspace::native(&alice, "same_session", &second, 0);
    let owner = device(DeviceScope::Owner, 60);
    assert!(turn.same_turn(&turn.clone()));
    assert!(!turn.same_turn(&next));
    assert!(!next.same_turn(&foreign));
    assert_eq!(
        owner.frame_session(&turn).as_deref(),
        Some("alice::owner::same_session")
    );
    assert!(owner.frame_session(&foreign).is_none());
    assert!(owner.frame_session(&expired).is_none());
    assert!(device(DeviceScope::Owner, 0).frame_session(&turn).is_none());
    assert!(
        device(DeviceScope::AllMobile, 60)
            .frame_session(&turn)
            .is_none()
    );
    drop(first);
    assert!(owner.frame_session(&turn).is_none());
    assert!(owner.frame_session(&next).is_some());
    Ok(())
}
