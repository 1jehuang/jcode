use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Notify;

const ENV: &str = "01234567-0123-4123-8123-0123456789ab";
const TURN: &str = "6d6b0208-1255-45cb-a4d3-53df31fe7dbe";
const OTHER: &str = "f4b80729-bae7-4117-95a3-9415b96ec16e";

async fn attach(
    addr: SocketAddr,
    grant: &str,
    turn: Option<&str>,
    client: &str,
    dir: &str,
    offer_form: bool,
) -> (u16, BufReader<TcpStream>, bool) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let recovery = turn
        .map(|id| format!("{TURN_ID_HEADER}: {id}\r\n"))
        .unwrap_or_default();
    let wire = if offer_form {
        CAP_WORKER_WIRE_V1
    } else {
        "wire.worker.v10"
    };
    let request = format!(
        "POST /v1/sessions/reconnect/worker HTTP/1.1\r\nHost: {addr}\r\n\
         {GRANT_HEADER}: {grant}\r\n{CLIENT_ENV_HEADER}: {client}\r\n\
         {ENV_NAME_HEADER}: device\r\n{WORKDIR_HEADER}: {dir}\r\n\
         {CAPABILITIES_HEADER}: {CAP_EXEC_WORKER_V1},{CAP_PROBE_ENV_V1},{wire}\r\n\
         {recovery}Upgrade: {WORKER_UPGRADE_PROTOCOL}\r\nConnection: Upgrade\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    let status = line.split_whitespace().nth(1).unwrap().parse().unwrap();
    let mut acknowledged = false;
    while line != "\r\n" {
        line.clear();
        assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
        if line.starts_with("X-Jcode-Worker-Wire:") {
            assert!(!acknowledged && offer_form && status == 101);
            assert_eq!(line, "X-Jcode-Worker-Wire: form.v1\r\n");
            acknowledged = true;
        }
    }
    (status, reader, acknowledged)
}

#[test]
fn inference_recovery_pins_the_device_but_uses_the_original_gateway_registration() {
    let id = uuid::Uuid::new_v4();
    let cap = format!("{CAP_INFERENCE_JOBS_V1}:{id}");
    assert_eq!(inference_pin(Some(&cap)), Some(id.into_bytes()));
    assert_eq!(inference_pin(Some(&format!("{cap},{cap}"))), None);
    assert_eq!(inference_pin(Some(CAP_INFERENCE_JOBS_V1)), None);
    let mut caps = WorkerCapabilities::default();
    let legacy = serde_json::to_vec(&caps).unwrap();
    caps.inference_pin = Some(id.into_bytes());
    let pinned = serde_json::to_vec(&caps).unwrap();
    assert_ne!(legacy, pinned);
    caps.inference_link = Some(uuid::Uuid::new_v4());
    assert_eq!(pinned, serde_json::to_vec(&caps).unwrap());
    caps.inference_pin = Some(uuid::Uuid::new_v4().into_bytes());
    assert_ne!(pinned, serde_json::to_vec(&caps).unwrap());
}

#[test]
fn legacy_binding_stays_recoverable_but_cannot_add_terminal_support() {
    let mut offer = Offer {
        provider: "worker".into(),
        workdir: None,
        name: None,
        client: None,
        idle_close: true,
        capabilities: WorkerCapabilities {
            probe: true,
            ..Default::default()
        },
    };
    assert_eq!(
        serde_json::to_string(&offer).unwrap(),
        r#"{"provider":"worker","workdir":null,"name":null,"client":null,"idle_close":true,"probe":true}"#
    );
    let original = offer.fingerprint();
    offer.capabilities.form_v1 = true;
    assert_eq!(offer.fingerprint(), original);
    offer.capabilities.bash_terminal = true;
    assert_ne!(offer.fingerprint(), original);
    offer.capabilities.bash_terminal = false;
    offer.capabilities.status = true;
    assert_ne!(offer.fingerprint(), original);
}

async fn round(via_successor: bool) {
    let volume = tempfile::tempdir().unwrap();
    let signer = TenantGrantSigner::new(SecretString::new("fixture key"));
    let grant =
        |tenant, provider, ttl| signer.issue(&TenantId::remote(tenant).unwrap(), provider, ttl);
    let initial = grant("customer", "openai", 90);
    let refreshed = grant("customer", "openai", 600);
    let token = refreshed.expose();
    let finish = Arc::new(Notify::new());
    let closed = Arc::new(Notify::new());
    let executions = Arc::new(AtomicUsize::new(0));
    let (first, second) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let start = |marker, count: Arc<AtomicUsize>| {
        let finished = finish.clone();
        let closed = closed.clone();
        let executions = executions.clone();
        ServerlessGateway::start_with_handlers(
            "127.0.0.1:0".parse().unwrap(),
            volume.path().into(),
            "unused".to_owned(),
            signer.clone(),
            GatewayHandlers {
                worker_attach: Some(Arc::new(
                    move |ctx, session, mut socket, dir, name, id, caps| {
                        assert_eq!(ctx.tenant_id().as_key(), "customer");
                        assert_eq!(session, "reconnect");
                        assert_eq!(dir.as_deref(), Some("/original"));
                        assert_eq!(name.as_deref(), Some("device"));
                        assert_eq!(id.as_deref(), Some(ENV));
                        assert!(caps.probe && !caps.bash_terminal);
                        let initial = count.fetch_add(1, Ordering::SeqCst) == 0;
                        assert_eq!(caps.form_v1, initial == via_successor);
                        if caps.form_v1 {
                            assert!(socket.nodelay().unwrap());
                        }
                        let closed = closed.clone();
                        Box::pin(async move {
                            while let Ok(ping) = socket.read_u8().await {
                                socket.write_u8(ping ^ marker).await.unwrap();
                            }
                            closed.notify_one();
                        })
                    },
                )),
                turn_executor: Some(Arc::new(move |_, _, _| {
                    assert_eq!(executions.fetch_add(1, Ordering::SeqCst), 0);
                    let finished = finished.clone();
                    Box::pin(async move {
                        finished.notified().await;
                        Ok(TurnResult {
                            response: "finished".into(),
                            context: None,
                            usage: None,
                            served_account: None,
                        })
                    })
                })),
                ..Default::default()
            },
        )
    };
    let owner = start(1, first.clone()).await.unwrap();
    let successor = start(2, second.clone()).await.unwrap();
    let addr = if via_successor {
        successor.addr()
    } else {
        owner.addr()
    };
    let (status, mut worker, acknowledged) = attach(
        owner.addr(),
        initial.expose(),
        None,
        ENV,
        "/original",
        via_successor,
    )
    .await;
    assert_eq!(status, 101);
    assert_eq!(acknowledged, via_successor);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let stream = client.post(format!("http://{}/v1/sessions/reconnect/turn", owner.addr()))
        .header(GRANT_HEADER, initial.expose()).header(TURN_ID_HEADER, TURN)
        .header(STREAM_TURN_HEADER, "1")
        .json(&serde_json::json!({"provider":"openai", "prompt":"one", "context":{"submitting_client_env":ENV}}))
        .send().await.unwrap().error_for_status().unwrap();
    // Do not replace a live worker or route an arbitrary caller into this process.
    let try_repair = |grant, id, env, cwd| attach(addr, grant, Some(id), env, cwd, true);
    assert_eq!(try_repair(token, TURN, ENV, "/original").await.0, 503);
    worker.get_mut().write_u8(42).await.unwrap();
    assert_eq!(worker.read_u8().await.unwrap(), 43);
    drop(worker);
    closed.notified().await;
    let wrong_tenant = grant("other", "openai", 600);
    let wrong_provider = grant("customer", "worker", 600);
    assert_eq!(try_repair("invalid", TURN, ENV, "/original").await.0, 403);
    for (grant, turn, env, cwd) in [
        (wrong_tenant.expose(), TURN, ENV, "/original"),
        (wrong_provider.expose(), TURN, ENV, "/original"),
        (token, OTHER, ENV, "/original"),
        (token, "not-an-id", ENV, "/original"),
        (token, TURN, OTHER, "/original"),
        (token, TURN, ENV, "/other"),
    ] {
        assert_eq!(try_repair(grant, turn, env, cwd).await.0, 409);
    }
    assert_eq!(first.load(Ordering::SeqCst), 1);
    let (a, b) = tokio::join!(
        try_repair(token, TURN, ENV, "/original"),
        try_repair(token, TURN, ENV, "/original")
    );
    let (mut reconnected, acknowledged, denied) = if a.0 == 101 {
        (a.1, a.2, b.0)
    } else {
        assert_eq!(b.0, 101);
        (b.1, b.2, a.0)
    };
    // The local owner saw the new offer. A rolling handoff did not.
    assert_eq!(acknowledged, !via_successor);
    assert_eq!(denied, 503);
    reconnected.get_mut().write_u8(62).await.unwrap();
    assert_eq!(reconnected.read_u8().await.unwrap(), 63);
    finish.notify_one();
    assert!(stream.text().await.unwrap().contains("finished"));
    drop(reconnected);
    closed.notified().await;
    assert_eq!(try_repair(token, TURN, ENV, "/original").await.0, 409);
    assert_eq!(first.load(Ordering::SeqCst), 2);
    assert_eq!(second.load(Ordering::SeqCst), 0);
    assert_eq!(executions.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn local_recovery_requires_the_original_offline_worker() {
    tokio::time::timeout(Duration::from_secs(15), round(false))
        .await
        .unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn rolling_recovery_reaches_the_only_live_executor() {
    tokio::time::timeout(Duration::from_secs(15), round(true))
        .await
        .unwrap();
}
