use super::*;
use jcode_serverless::{
    SecretString,
    auth_proxy::{GRANT_HEADER, TenantGrantSigner},
    gateway::{
        DeviceScope, ENV_NAME_HEADER, GatewayHandlers, MOBILE_DEVICE_PATH, MOBILE_DEVICE_PROTOCOL,
        MOBILE_SHARE_HEADER, ServerlessGateway, WORKDIR_HEADER,
    },
};
use tokio::{io::AsyncWriteExt, net::TcpStream, time::timeout};

#[cfg(target_os = "linux")]
impl Pool {
    // Test-only selection pin for the two-way, real gateway upgrade exercise.
    pub(in crate::tool::remote_exec) fn test_pin(
        &self,
        owner: &TenantId,
    ) -> Option<(Arc<Client>, impl Sized + use<>)> {
        let devices = self.devices.lock().unwrap();
        let entry = devices.get(owner)?.values().next()?;
        let client = entry.client.get()?.clone();
        client.online().then(|| (client, entry.clone()))
    }
}

#[tokio::test]
async fn idle_drain_excludes_new_pins_until_the_client_is_offline() -> Result<()> {
    // Only the authenticated gateway can construct a MobileDevice. Take over
    // its loopback socket here so we can drive the drain check synchronously.
    let root = tempfile::tempdir()?;
    let signer = TenantGrantSigner::new(SecretString::new("drain-test"));
    let owner = TenantId::remote("alice")?;
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let gateway = ServerlessGateway::start_with_handlers(
        "127.0.0.1:0".parse()?,
        root.path().into(),
        "http://127.0.0.1:1".into(),
        signer.clone(),
        GatewayHandlers {
            account_verifier: Some(Arc::new(|id| Box::pin(async move { TenantId::remote(id) }))),
            mobile_device: Some(Arc::new(move |device, stream| {
                let _ = tx.try_send((device, stream));
                Box::pin(async { Ok(()) })
            })),
            ..Default::default()
        },
    )
    .await?;
    let grant = signer.issue(&owner, "worker", 60);
    let mut peer = TcpStream::connect(gateway.addr()).await?;
    let request = format!(
        "POST {MOBILE_DEVICE_PATH} HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\n\
         Upgrade: {MOBILE_DEVICE_PROTOCOL}\r\n{GRANT_HEADER}: {}\r\nAuthorization: Bearer alice\r\n\
         {ENV_NAME_HEADER}: laptop\r\n{WORKDIR_HEADER}: /fixture\r\n{MOBILE_SHARE_HEADER}: {}\r\n\r\n",
        grant.expose(),
        DeviceScope::Owner.as_str(),
    );
    peer.write_all(request.as_bytes()).await?;
    let (device, mut socket) = timeout(Duration::from_secs(3), rx.recv()).await?.unwrap();
    let pool = Arc::new(Pool::default());
    let registration = pool.reserve(device).unwrap();
    let link = &registration.connection;
    link.device.accept(&mut socket).await?;
    let (r, w) = socket.into_split();
    let (client, closed) = spawn_client_io(BufReader::new(r), w, None, None, None, Wire::Json);
    let client = link.client.get_or_init(|| client);

    // Selection wins: even a candidate between visible() and select() pins
    // the connection, without any RPC yet in the client's pending table.
    let candidate = pool.devices.lock().unwrap()[&owner]["laptop"].clone();
    assert!(!registration.retire_if_unselected(|| panic!("pinned client retired")));
    assert!(client.online());
    drop(candidate);

    // Drain wins: probe the exact former race window instead of relying on
    // a thread schedule. A selector must not clone the link in this interval.
    let release = || {
        assert!(matches!(
            pool.devices.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        ));
        client.release_if_idle().is_ok()
    };
    let pending = client.submit(Frame::ReceiptLookup {
        id: 1,
        session_id: owner.session_key("owner::session"),
    })?;
    assert!(!registration.retire_if_unselected(release));
    assert!(client.online());
    drop(pending);
    assert!(registration.retire_if_unselected(release));
    let checked = pool.devices.lock().unwrap()[&owner]["laptop"].clone();
    assert!(!checked.client.get().unwrap().online());
    let _ = timeout(Duration::from_secs(3), closed).await?;
    Ok(())
}
