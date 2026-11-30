//! Purpose: Exercise durable pairing and revocation across real loopback gateway connections.
//! Invariants: Fixtures own isolated registry paths and loopback streams without production services.
//! Outbound module/file tree:
//! crates/jcode-base/src/gateway/lifecycle_tests.rs
//! ├── crates/jcode-base/src/gateway.rs
//! ├── crates/jcode-base/src/gateway/authority.rs
//! ├── crates/jcode-base/src/gateway/control.rs
//! ├── crates/jcode-base/src/gateway/registry.rs
//! ├── crates/jcode-base/src/transport/mod.rs
//! ├── external: std [test]
//! ├── external: tempfile [test]
//! ├── external: tokio [test]
//! └── external: tokio_tungstenite [test]
use super::*;
use futures::{SinkExt, StreamExt};
use std::{path::PathBuf, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

struct Fixture {
    _temp: tempfile::TempDir,
    path: PathBuf,
    authority: authority::Authority,
    addr: SocketAddr,
    clients: tokio::sync::mpsc::UnboundedReceiver<GatewayClient>,
    listener: tokio::task::JoinHandle<Result<()>>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.listener.abort();
    }
}
impl Fixture {
    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("devices.json");
        let authority = authority::Authority::new(path.clone()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, clients) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(run_listener(listener, authority.clone(), tx));
        Self {
            _temp: temp,
            path,
            authority,
            addr,
            clients,
            listener: task,
        }
    }
    fn code(&self) -> String {
        self.authority
            .update(|registry| Ok(registry.generate_pairing_code()))
            .unwrap()
    }
    async fn pair(&self, id: &str) -> String {
        let body =
            serde_json::json!({"code":self.code(), "device_id":id, "device_name":id}).to_string();
        let reply = self.http(&body).await;
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
        serde_json::from_str::<serde_json::Value>(reply.split("\r\n\r\n").nth(1).unwrap()).unwrap()
            ["token"]
            .as_str()
            .unwrap()
            .to_string()
    }
    async fn http(&self, body: &str) -> String {
        let mut tcp = tokio::net::TcpStream::connect(self.addr).await.unwrap();
        tcp.write_all(
            format!(
                "POST /pair HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        let mut reply = String::new();
        tokio::time::timeout(Duration::from_secs(3), tcp.read_to_string(&mut reply))
            .await
            .unwrap()
            .unwrap();
        reply
    }
    async fn connect(&mut self, token: &str) -> (Socket, crate::transport::Stream) {
        let socket = tokio_tungstenite::connect_async(self.request(token))
            .await
            .unwrap()
            .0;
        let client = tokio::time::timeout(Duration::from_secs(3), self.clients.recv())
            .await
            .unwrap()
            .unwrap();
        (socket, client.stream)
    }
    fn request(&self, token: &str) -> tokio_tungstenite::tungstenite::http::Request<()> {
        let mut request = format!("ws://{}/ws", self.addr)
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("authorization", format!("Bearer {token}").parse().unwrap());
        request
    }
    async fn denied(&self, token: &str) {
        match tokio_tungstenite::connect_async(self.request(token))
            .await
            .unwrap_err()
        {
            tokio_tungstenite::tungstenite::Error::Http(response) => {
                assert_eq!(response.status(), 401)
            }
            error => panic!("Expected HTTP 401, got {error}"),
        }
    }
}
async fn text(socket: &mut Socket) -> String {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match socket.next().await.unwrap().unwrap() {
                Message::Text(text) => return text,
                Message::Ping(data) => socket.send(Message::Pong(data)).await.unwrap(),
                _ => {}
            }
        }
    })
    .await
    .unwrap()
}
async fn closed(socket: &mut Socket) {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match socket.next().await {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => break,
                Some(Ok(Message::Text(text))) => panic!("Revoked relay delivered {text}"),
                _ => {}
            }
        }
    })
    .await
    .expect("revoked socket must close promptly");
}

#[tokio::test]
async fn gateway_revoke_live_relay_is_scoped_and_survives_restart() {
    let mut fixture = Fixture::new().await;
    let token = fixture.pair("phone").await;
    let unrelated = fixture.pair("laptop").await;
    let (mut phone, phone_stream) = fixture.connect(&token).await;
    let (mut laptop, mut laptop_stream) = fixture.connect(&unrelated).await;
    let mut phone_stream = BufReader::new(phone_stream);
    phone
        .send(Message::Text("{\"request\":1}".into()))
        .await
        .unwrap();
    let mut line = String::new();
    phone_stream.read_line(&mut line).await.unwrap();
    assert_eq!(line, "{\"request\":1}\n");
    phone_stream
        .get_mut()
        .write_all(b"{\"event\":1}\n")
        .await
        .unwrap();
    assert_eq!(text(&mut phone).await, "{\"event\":1}");
    // A separate authority models the CLI process, so this tests disk refresh,
    // not only a local atomic flag or a notification from the relay owner.
    assert_eq!(
        authority::revoke(fixture.path.clone(), "phone").unwrap(),
        vec!["phone"]
    );
    closed(&mut phone).await;
    assert_eq!(phone_stream.read_line(&mut String::new()).await.unwrap(), 0);
    laptop_stream
        .write_all(b"still authorized\n")
        .await
        .unwrap();
    assert_eq!(text(&mut laptop).await, "still authorized");
    fixture.denied(&token).await;
    fixture.listener.abort();
    let restarted = authority::Authority::new(fixture.path.clone()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    fixture.addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    fixture.clients = rx;
    fixture.listener = tokio::spawn(run_listener(listener, restarted, tx));
    fixture.denied(&token).await;
    let (_socket, _stream) = fixture.connect(&unrelated).await;
}

#[tokio::test]
async fn gateway_repair_rotates_connected_token_and_replay_is_denied() {
    let mut fixture = Fixture::new().await;
    let token = fixture.pair("phone").await;
    let (mut socket, _stream) = fixture.connect(&token).await;
    let replacement = fixture.pair("phone").await;
    closed(&mut socket).await;
    fixture.denied(&token).await;
    let (_socket, _stream) = fixture.connect(&replacement).await;
}

#[tokio::test]
async fn gateway_revision_before_wait_is_not_lost() {
    let fixture = Fixture::new().await;
    let token = fixture.pair("phone").await;
    let mut revision = fixture.authority.subscribe().unwrap();
    assert!(
        revision
            .borrow_and_update()
            .validate_token(&token)
            .is_some()
    );
    fixture
        .authority
        .update(|registry| {
            registry.devices.clear();
            Ok(())
        })
        .unwrap();
    // Publish before changed() is polled, including the admission-to-relay gap.
    tokio::time::timeout(Duration::from_secs(1), revision.changed())
        .await
        .unwrap()
        .unwrap();
    assert!(
        revision
            .borrow_and_update()
            .validate_token(&token)
            .is_none()
    );
    fixture.denied(&token).await;
}

#[tokio::test]
async fn gateway_revoke_immediately_after_upgrade_cannot_miss_relay_waiter() {
    let fixture = Fixture::new().await;
    for index in 0..12 {
        let id = format!("race-{index}");
        let token = fixture.pair(&id).await;
        let mut socket = tokio_tungstenite::connect_async(fixture.request(&token))
            .await
            .unwrap()
            .0;
        // Do not wait for the virtual client stream. The revoke can happen
        // before the relay has first polled its revision-wait future.
        authority::revoke(fixture.path.clone(), &id).unwrap();
        closed(&mut socket).await;
        fixture.denied(&token).await;
    }
}

#[test]
fn gateway_concurrent_transactions_preserve_unrelated_devices() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("devices.json");
    let authority = authority::Authority::new(path.clone()).unwrap();
    authority
        .update(|registry| {
            registry.pair_device("phone".into(), "phone".into(), None);
            Ok(())
        })
        .unwrap();
    std::thread::scope(|scope| {
        let path = &path;
        scope.spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            loop {
                match authority::revoke(path.clone(), "phone") {
                    Ok(_) => return,
                    Err(error) => assert!(
                        std::time::Instant::now() < deadline,
                        "revoke stayed busy: {error:#}"
                    ),
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        scope.spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            loop {
                let result = authority::Authority::new(path.clone())
                    .unwrap()
                    .update(|registry| {
                        registry.pair_device("laptop".into(), "laptop".into(), None);
                        Ok(())
                    });
                match result {
                    Ok(()) => return,
                    Err(error) => assert!(
                        std::time::Instant::now() < deadline,
                        "pair stayed busy: {error:#}"
                    ),
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        });
    });
    let registry = authority::load(&path).unwrap();
    assert_eq!(registry.devices.len(), 1);
    assert_eq!(registry.devices[0].id, "laptop");
}

#[tokio::test]
async fn gateway_disk_failure_never_acknowledges_revoke_or_pair() {
    let fixture = Fixture::new().await;
    let token = fixture.pair("phone").await;
    let body = serde_json::json!({"code":fixture.code(),"device_id":"other","device_name":"other"})
        .to_string();
    let original = std::fs::read(&fixture.path).unwrap();
    // A directory at the destination deterministically fails atomic replacement,
    // even under root, unlike chmod-based disk failure tests.
    std::fs::remove_file(&fixture.path).unwrap();
    std::fs::create_dir(&fixture.path).unwrap();
    assert!(authority::revoke(fixture.path.clone(), "phone").is_err());
    assert!(fixture.http(&body).await.starts_with("HTTP/1.1 503"));
    std::fs::remove_dir(&fixture.path).unwrap();
    std::fs::write(&fixture.path, &original).unwrap();
    assert!(
        authority::load(&fixture.path)
            .unwrap()
            .validate_token(&token)
            .is_some()
    );
    // Fail the durable write after a successful transactional read and edit.
    let directory = fixture._temp.path().join("write-failure");
    std::fs::create_dir(&directory).unwrap();
    let path = directory.join("devices.json");
    std::fs::write(&path, &original).unwrap();
    let authority = authority::Authority::new(path.clone()).unwrap();
    let mut revision = authority.subscribe().unwrap();
    revision.borrow_and_update();
    let moved = fixture._temp.path().join("moved");
    let result = authority.update(|registry| {
        registry.devices.retain(|device| device.id != "phone");
        std::fs::rename(&directory, &moved)?;
        Ok(())
    });
    assert!(
        result.is_err(),
        "write failure must never acknowledge revoke"
    );
    assert!(
        !revision.has_changed().unwrap(),
        "failed writes must not publish revocation"
    );
    assert!(revision.borrow().validate_token(&token).is_some());
    std::fs::rename(&moved, &directory).unwrap();
    assert!(
        authority::load(&path)
            .unwrap()
            .validate_token(&token)
            .is_some()
    );
}

#[tokio::test]
async fn gateway_external_lock_is_bounded_and_does_not_acknowledge_revoke() {
    let mut fixture = Fixture::new().await;
    let token = fixture.pair("phone").await;
    let (mut socket, mut stream) = fixture.connect(&token).await;
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(fixture.path.with_extension("lock"))
        .unwrap();
    lock.lock().unwrap();
    let start = std::time::Instant::now();
    let result = authority::revoke(fixture.path.clone(), "phone");
    assert!(result.unwrap_err().to_string().contains("busy"));
    assert!(start.elapsed() < Duration::from_secs(1));
    // The monitor has several opportunities to observe normal contention.
    tokio::time::sleep(Duration::from_millis(250)).await;
    stream.write_all(b"still authorized\n").await.unwrap();
    assert_eq!(text(&mut socket).await, "still authorized");
    assert!(
        authority::load(&fixture.path)
            .unwrap()
            .validate_token(&token)
            .is_some()
    );
    drop(lock);
    authority::revoke(fixture.path.clone(), "phone").unwrap();
    closed(&mut socket).await;
}
