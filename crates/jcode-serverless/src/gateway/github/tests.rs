use super::*;
use serde_json::json;
use tokio::time::timeout;

const TOKEN: &str = "github_pat_fixture_not_an_actual_personal_token";
const REFS: &str = "owner/my-repo.git/info/refs?service=git-upload-pack";

fn envelope() -> serde_json::Value {
    json!({"request":{"content":"hello"},"github":{"token":TOKEN,"login":"dev-owner","id":456}})
}

#[test]
fn private_envelope_allows_no_command_or_header_injection() {
    let relay = Relay::default();
    let json = envelope().to_string();
    let (body, access) = relay.open(json.as_bytes()).unwrap();
    assert_eq!(body, br#"{"content":"hello"}"#);
    let mut cmd = "git status".to_owned();
    let ticket = access
        .configure(&mut cmd, "https://runtime.jcode.sh")
        .unwrap();
    assert!(cmd.ends_with("\ngit status"));
    assert!(cmd.contains("456+dev-owner@users.noreply.github.com"));
    assert!(!cmd.contains(TOKEN));
    assert!(cmd.contains(&ticket.id.simple().to_string()));
    for (key, bad) in [
        ("login", json!("dev' $(false)")),
        ("login", json!("foo\nbar")),
        ("login", json!("x".repeat(40))),
        ("login", json!("-owner")),
        ("token", json!("ghp_not_a_fine_grained_token")),
        ("token", json!("ghr_refresh_never_allowed_here")),
        ("token", json!("ghs_installation_never_allowed_here")),
        ("token", json!("gho_short")),
        ("token", json!("gho_example_access_fixture_only\r\nX: y")),
        ("refresh_token", json!("ghr_refresh_never_allowed_here")),
        ("token", json!(format!("{TOKEN}\r\nX: y"))),
        ("id", json!(0)),
        ("id", json!("456")),
        ("url", json!("http://example.org")),
    ] {
        let mut data = envelope();
        data["github"][key] = bad;
        assert!(relay.open(data.to_string().as_bytes()).is_none());
    }
}

/// Serve the real gateway request parser, including the pre-auth Git route.
async fn listener(root: &std::path::Path, relay: Relay) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let root = root.to_owned();
    let mut metrics = GatewayMetrics::new(String::new(), root.clone());
    metrics.github = relay;
    let metrics = Arc::new(StdMutex::new(metrics));
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let signer = TenantGrantSigner::new(SecretString::new("fixture"));
            tokio::spawn(handle_request(
                stream,
                root.clone(),
                String::new(),
                signer,
                Default::default(),
                metrics.clone(),
            ));
        }
    });
    addr
}

async fn send(addr: SocketAddr, path: &str, headers: &str) -> String {
    let mut socket = TcpStream::connect(addr).await.unwrap();
    socket
        .write_all(
            format!("GET {PREFIX}{path} HTTP/1.1\r\nHost: localhost\r\n{headers}\r\n").as_bytes(),
        )
        .await
        .unwrap();
    let mut result = String::new();
    socket.read_to_string(&mut result).await.unwrap();
    result
}

#[tokio::test]
async fn relay_denies_foreign_expired_and_non_git_requests_and_never_follows_redirects() {
    let root = tempfile::tempdir().unwrap();
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay = Relay {
        upstream: Some(upstream.local_addr().unwrap()),
        ..Relay::default()
    };
    let addr = listener(root.path(), relay.clone()).await;
    let (_, access) = relay.open(envelope().to_string().as_bytes()).unwrap();
    let issue = || {
        access
            .configure(&mut String::new(), "https://runtime.jcode.sh")
            .unwrap()
    };
    let header = |ticket: &GitHubCommand| {
        format!("Authorization: Bearer {TICKET}{}\r\n", ticket.id.simple())
    };
    let ticket = issue();
    let auth = header(&ticket);
    assert!(send(addr, REFS, "").await.starts_with("HTTP/1.1 403"));
    assert!(
        send(addr, REFS, &auth.repeat(2))
            .await
            .starts_with("HTTP/1.1 400")
    );
    assert!(
        send(addr, REFS, &format!("{auth}Transfer-Encoding: chunked\r\n"))
            .await
            .starts_with("HTTP/1.1 400")
    );
    assert!(
        send(addr, REFS, &format!("{auth}Content-Length: 33554433\r\n"))
            .await
            .starts_with("HTTP/1.1 413")
    );
    for path in [
        "../other.git/info/refs?service=git-upload-pack",
        "user/repo.git/git-receive-pack",
        "owner/other.git/config",
        "owner/%2e%2e/info/refs?service=git-upload-pack",
        "owner/repo.git/info/refs?service=git-receive-pack&next=/user",
        "owner/repo.git/objects/info/packs",
        "https://elsewhere/repo.git/info/refs?service=git-upload-pack",
    ] {
        assert!(send(addr, path, &auth).await.starts_with("HTTP/1.1 404"));
    }
    let other = listener(root.path(), Relay::default()).await;
    assert!(send(other, REFS, &auth).await.starts_with("HTTP/1.1 403"));
    drop(ticket);
    assert!(send(addr, REFS, &auth).await.starts_with("HTTP/1.1 403"));
    let ticket = issue();
    let valid = header(&ticket);
    let response = async {
        let (mut stream, _) = upstream.accept().await.unwrap();
        let mut request = String::new();
        let mut reader = BufReader::new(&mut stream);
        while !request.ends_with("\r\n\r\n") {
            assert_ne!(reader.read_line(&mut request).await.unwrap(), 0);
        }
        assert!(
            request.contains("Basic ") && !request.contains(TICKET) && !request.contains("Cookie")
        );
        let redirect = format!(
            "HTTP/1.1 302 Found\r\nLocation: http://{addr}/other\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{TOKEN}",
            TOKEN.len()
        );
        stream.write_all(redirect.as_bytes()).await.unwrap();
    };
    let (reply, _) = tokio::join!(send(addr, REFS, &valid), response);
    assert!(
        reply.starts_with("HTTP/1.1 502") && !reply.contains(TOKEN) && !reply.contains("Location")
    );
    drop(access);
    assert!(send(addr, REFS, &valid).await.starts_with("HTTP/1.1 403"));
    assert!(
        timeout(Duration::from_millis(30), upstream.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn short_git_advertisement_cannot_look_like_a_complete_pack() -> Result<()> {
    let root = tempfile::tempdir()?;
    let upstream = TcpListener::bind("127.0.0.1:0").await?;
    let relay = Relay {
        upstream: Some(upstream.local_addr()?),
        ..Relay::default()
    };
    let addr = listener(root.path(), relay.clone()).await;
    let (_, access) = relay.open(envelope().to_string().as_bytes()).unwrap();
    let ticket = access
        .configure(&mut String::new(), "https://runtime.jcode.sh")
        .unwrap();
    let auth = format!("Authorization: Bearer {TICKET}{}\r\n", ticket.id.simple());
    let short_reply = async {
        let (stream, _) = upstream.accept().await?;
        let mut reader = BufReader::new(stream);
        let mut request = String::new();
        while !request.ends_with("\r\n\r\n") {
            assert_ne!(reader.read_line(&mut request).await?, 0);
        }
        reader.get_mut().write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/x-git-upload-pack-advertisement\r\nContent-Length: 10\r\nConnection: close\r\n\r\nabc").await
    };
    let (reply, sent) = tokio::join!(send(addr, REFS, &auth), short_reply);
    sent?;
    assert!(reply.starts_with("HTTP/1.1 200"));
    assert!(!reply.ends_with("\r\n0\r\n\r\n"));
    assert!(!reply.contains(TICKET) && !reply.contains(TOKEN));
    Ok(())
}

#[cfg(target_os = "linux")]
mod git;
