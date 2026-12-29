use super::*;
use jcode_serverless::gateway::DeviceScope;
use reqwest::header::AUTHORIZATION;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

fn response_body(expires: u64) -> Value {
    json!({
        "tenant_id":"owner-a", "provider":"worker", "expires_in":3600,
        "grant":format!("owner-a:worker:{expires}.{}", "a".repeat(64))
    })
}

#[test]
fn exchange_is_read_only_and_device_secrets_are_header_only_and_redacted() {
    let client = client().unwrap();
    let token = SecretString::new("token-canary");
    let request = exchange(&client, &token).build().unwrap();
    assert_eq!(
        request.url().as_str(),
        "https://runtime.jcode.sh/v1/auth/exchange"
    );
    assert_eq!(request.method(), "POST");
    let body: Value = serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap();
    assert_eq!(
        body,
        json!({"account_token":"token-canary", "provider":"worker", "credentials":{}})
    );
    assert!(!format!("{request:?}").contains("token-canary"));
    for scope in ["*", "session_exec-test", "@owner-v1"] {
        let device = Device {
            name: "xps14".into(),
            workdir: "/work dir".into(),
            scope: DeviceScope::parse(scope).unwrap(),
        };
        let (grant, expires) =
            checked_grant(response_body(4600).to_string().as_bytes(), "owner-a", 1000).unwrap();
        assert_eq!(expires, UNIX_EPOCH + Duration::from_secs(4600));
        let request = upgrade(&client, &device, &token, grant).build().unwrap();
        assert_eq!(
            request.url().as_str(),
            "https://runtime.jcode.sh/v1/mobile/device"
        );
        assert_eq!(request.method(), "POST");
        assert_eq!(request.version(), Version::HTTP_11);
        assert!(request.body().is_none());
        let headers = request.headers();
        assert_eq!(headers[AUTHORIZATION], "Bearer token-canary");
        assert!(headers[AUTHORIZATION].is_sensitive() && headers[GRANT_HEADER].is_sensitive());
        assert_eq!(headers[UPGRADE], MOBILE_DEVICE_PROTOCOL);
        assert_eq!(headers[CONNECTION], "Upgrade");
        assert_eq!(headers[ENV_NAME_HEADER], "xps14");
        assert_eq!(headers[WORKDIR_HEADER], "/work dir");
        assert_eq!(headers[MOBILE_SHARE_HEADER], scope);
        assert_eq!(
            headers[CAPABILITIES_HEADER],
            format!("{CAP_ENV_STATUS_V1},{CAP_WORKER_WIRE_V1}")
        );
        assert!(!format!("{request:?}").contains("token-canary"));
        assert!(!format!("{request:?}").contains("owner-a:worker:"));
    }
}

#[test]
fn mismatched_or_malformed_grants_never_authorize_a_device() {
    let signature = "a".repeat(64);
    for (key, value) in [
        ("tenant_id", json!("other")),
        ("provider", json!("openai")),
        ("grant", json!(format!("other:worker:4600.{signature}"))),
        ("grant", json!(format!("owner-a:openai:4600.{signature}"))),
        ("grant", json!(format!("owner-a:worker:1000.{signature}"))),
        (
            "grant",
            json!(format!("owner-a:worker:4600.{signature}\r\nx: injected")),
        ),
        ("imported_providers", json!(1)),
        ("expires_in", json!(0)),
    ] {
        let mut body = response_body(4600);
        body[key] = value;
        assert_eq!(
            checked_grant(body.to_string().as_bytes(), "owner-a", 1000),
            Err(BAD_GRANT)
        );
    }
}

// Rewrite only the test request, not the production client or URL factory.
async fn loopback(mut request: reqwest::Request, reply: String) -> (Response, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}{}",
        listener.local_addr().unwrap(),
        request.url().path()
    );
    *request.url_mut() = url.parse().unwrap();
    let client = Client::builder()
        .http1_only()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .unwrap();
    let server = async {
        let mut stream = BufReader::new(listener.accept().await.unwrap().0);
        let mut content_length = 0;
        loop {
            let mut line = String::new();
            assert!(stream.read_line(&mut line).await.unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            if let Some(len) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                content_length = len.trim().parse().unwrap();
            }
        }
        stream
            .read_exact(&mut vec![0u8; content_length])
            .await
            .unwrap();
        stream.write_all(reply.as_bytes()).await.unwrap();
        stream.into_inner()
    };
    let (response, peer) = timeout(Duration::from_secs(5), async {
        tokio::join!(client.execute(request), server)
    })
    .await
    .unwrap();
    (response.unwrap(), peer)
}

#[tokio::test]
async fn loopback_upgrade_preserves_pipelined_bytes_and_remains_bidirectional() {
    let client = client().unwrap();
    let token = SecretString::new("fake");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let body = response_body(now + 3600).to_string();
    let reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let (response, _) = loopback(exchange(&client, &token).build().unwrap(), reply).await;
    let (grant, _) = grant(response, "owner-a").await.unwrap();
    let device = Device {
        name: "dev".into(),
        workdir: "/work".into(),
        scope: DeviceScope::AllMobile,
    };
    let request = upgrade(&client, &device, &token, grant).build().unwrap();
    let reply = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: {MOBILE_DEVICE_PROTOCOL}\r\nConnection: Upgrade\r\n\r\nfirst\n"
    );
    let (response, mut peer) = loopback(request, reply).await;
    let (mut stream, wire) = upgraded(response).await.unwrap();
    assert_eq!(wire, Wire::Json);
    let mut bytes = [0; 6];
    timeout(Duration::from_secs(5), stream.read_exact(&mut bytes))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&bytes, b"first\n");
    stream.write_all(b"reply\n").await.unwrap();
    timeout(Duration::from_secs(5), peer.read_exact(&mut bytes))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&bytes, b"reply\n");
}

#[tokio::test]
async fn shared_worker_wire_keeps_scope_checks_after_upgrade() -> anyhow::Result<()> {
    use super::super::{Frame, Lease};
    let root = tempfile::tempdir()?;
    let device = Device::scoped(
        Some("dev".into()),
        Some(root.path().into()),
        DeviceScope::AllMobile,
    )?;
    let request = upgrade(
        &client()?,
        &device,
        &SecretString::new("fake"),
        HeaderValue::from_static("fixture"),
    )
    .build()?;
    let mut bytes = Vec::new();
    Wire::FormV1.encode(&Frame::EnvPing { id: 1 }, &mut bytes)?;
    let reply = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: {MOBILE_DEVICE_PROTOCOL}\r\nConnection: Upgrade\r\nX-Jcode-Worker-Wire: form.v1\r\n\r\n{}",
        String::from_utf8(bytes)?
    );
    let (response, peer) = loopback(request, reply).await;
    let (stream, wire) = upgraded(response).await.unwrap();
    assert_eq!(wire, Wire::FormV1);
    let dir = device.workdir.clone();
    let worker =
        tokio::spawn(async move { device.serve(stream, wire, Lease::Fixture("owner-a")).await });
    let mut peer = BufReader::new(peer);
    assert!(matches!(
        timeout(Duration::from_secs(5), wire.read(&mut peer)).await??,
        Some(Frame::EnvPong { id: 1 })
    ));
    let mut bytes = Vec::new();
    wire.encode(
        &Frame::Call {
            id: 2,
            name: "read".into(),
            input: json!({}),
            working_dir: Some(dir.into()),
            session_id: "other::mobile::session_exec-test".into(),
            message_id: "m".into(),
            tool_call_id: "t".into(),
            bash_terminal_v1: None,
        },
        &mut bytes,
    )?;
    peer.write_all(&bytes).await?;
    assert!(
        timeout(Duration::from_secs(5), worker)
            .await??
            .unwrap_err()
            .to_string()
            .contains("out-of-scope")
    );
    Ok(())
}

#[tokio::test]
async fn redirects_downgrades_and_ambiguous_upgrades_fail_closed() {
    let client = client().unwrap();
    assert!(
        client
            .get("http://127.0.0.1:1")
            .send()
            .await
            .unwrap_err()
            .is_builder()
    );
    let token = SecretString::new("fake");
    let device = Device {
        name: "dev".into(),
        workdir: "/work".into(),
        scope: DeviceScope::AllMobile,
    };
    for reply in [
        "HTTP/1.1 307 Moved\r\nLocation: https://other.invalid".to_owned(),
        "HTTP/1.1 200 OK".to_owned(),
        "HTTP/1.1 403 Denied".to_owned(),
        format!(
            "HTTP/1.0 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: {MOBILE_DEVICE_PROTOCOL}"
        ),
        "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: jcode-worker"
            .to_owned(),
        format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: {MOBILE_DEVICE_PROTOCOL}"),
        format!(
            "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: {MOBILE_DEVICE_PROTOCOL}\r\nUpgrade: wrong"
        ),
        format!(
            "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: {MOBILE_DEVICE_PROTOCOL}\r\nX-Jcode-Worker-Wire: form.v10"
        ),
        format!(
            "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: {MOBILE_DEVICE_PROTOCOL}\r\nX-Jcode-Worker-Wire: form.v1\r\nx-jcode-worker-wire: form.v1"
        ),
    ] {
        let request = upgrade(
            &client,
            &device,
            &token,
            HeaderValue::from_static("fixture"),
        )
        .build()
        .unwrap();
        let (response, _) = loopback(request, format!("{reply}\r\n\r\nsecret-canary")).await;
        let error = upgraded(response).await.err().unwrap();
        assert!(matches!(error, Failure::Stop(_)));
        assert!(!format!("{error:?}").contains("secret-canary"));
    }
}

#[tokio::test]
async fn only_device_upgrades_report_a_name_conflict() {
    let request = exchange(&client().unwrap(), &SecretString::new("fake"))
        .build()
        .unwrap();
    let (response, _) = loopback(request, "HTTP/1.1 409 Conflict\r\n\r\n".into()).await;
    assert!(matches!(
        expect(&response, StatusCode::OK),
        Err(Failure::Stop(_))
    ));
    assert_eq!(upgraded(response).await.err(), Some(Failure::Conflict));
}

#[tokio::test]
async fn exchange_retries_outages_not_redirects_auth_failures_or_unbounded_data() {
    let client = client().unwrap();
    for (status, retry) in [(307, false), (401, false), (503, true), (200, false)] {
        let request = exchange(&client, &SecretString::new("fake"))
            .build()
            .unwrap();
        let reply = format!(
            "HTTP/1.1 {status} response\r\nLocation: https://other.invalid\r\nContent-Length: {}\r\n\r\nsecret-canary",
            MAX_BODY + 1,
        );
        let (response, _peer) = loopback(request, reply).await;
        let error = timeout(Duration::from_secs(5), grant(response, "owner-a"))
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(error == Failure::Retry, retry);
        assert!(!format!("{error:?}").contains("secret-canary"));
    }
}
