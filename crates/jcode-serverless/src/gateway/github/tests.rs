use super::*;
use serde_json::json;
use tokio::time::timeout;

const TOKEN: &str = "github_pat_fixture_not_an_actual_personal_token";
const REFS: &str = "owner/my-repo.git/info/refs?service=git-upload-pack";

const GUEST: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);
const OTHER: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 2);

pub(super) fn workspace(
    tenant: &str,
    session: &str,
    expires: u64,
) -> (Arc<SecretString>, MobileWorkspace) {
    let dir = tempfile::tempdir().unwrap();
    let ctx = TenantContext::remote(
        TenantId::remote(tenant).unwrap(),
        dir.path(),
        "http://127.0.0.1:1",
        SecretString::new("fixture"),
    )
    .unwrap();
    let account = Arc::new(SecretString::new("test-only"));
    let workspace = MobileWorkspace::native(&ctx, session, &account, expires);
    (account, workspace)
}

fn linked(credentials: Credentials) -> (Arc<SecretString>, Arc<Access>, GitHubGuest) {
    let (account, mut turn) = workspace("a", "chat", u64::MAX);
    let access = credentials.bind(&mut turn);
    (account, access, turn.github_guest(GUEST))
}

pub(super) fn envelope() -> serde_json::Value {
    json!({"request":{"content":"hello"},"github":{"token":TOKEN,"login":"dev-owner","id":456}})
}

#[test]
fn private_envelope_allows_no_command_or_header_injection() {
    let relay = Relay::default();
    let json = envelope().to_string();
    let (body, access) = relay.open(json.as_bytes()).unwrap();
    assert_eq!(body, br#"{"content":"hello"}"#);
    let (_account, access, guest) = linked(access);
    let mut cmd = "git status".to_owned();
    let ticket = access
        .configure(&guest, &mut cmd, "https://runtime.jcode.sh")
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
    let (_account, access, guest) = linked(access);
    let issue = || {
        access
            .configure(&guest, &mut String::new(), "https://runtime.jcode.sh")
            .unwrap()
    };
    let header = |ticket: &GitHubCommand| {
        format!(
            "Authorization: Bearer {TICKET}{}\r\nX-Forwarded-For: {GUEST}\r\n",
            ticket.id.simple()
        )
    };
    let ticket = issue();
    let auth = header(&ticket);
    assert!(send(addr, REFS, "").await.starts_with("HTTP/1.1 403"));
    let only_ticket = format!("Authorization: Bearer {TICKET}{}\r\n", ticket.id.simple());
    for (observation, code) in [
        (String::new(), 403),
        (format!("X-Forwarded-For: {OTHER}\r\n"), 403),
        (format!("X-Forwarded-For: {OTHER}, {GUEST}\r\n"), 400),
        (
            format!("X-Forwarded-For: {GUEST}\r\nx-forwarded-for: {GUEST}\r\n"),
            400,
        ),
    ] {
        let result = send(addr, REFS, &format!("{only_ticket}{observation}")).await;
        assert!(result.starts_with(&format!("HTTP/1.1 {code}")));
        assert!(!result.contains(TOKEN) && !result.contains(TICKET));
    }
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
    let (_account, access, guest) = linked(access);
    let ticket = access
        .configure(&guest, &mut String::new(), "https://runtime.jcode.sh")
        .unwrap();
    let auth = format!(
        "Authorization: Bearer {TICKET}{}\r\nX-Forwarded-For: {GUEST}\r\n",
        ticket.id.simple()
    );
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

#[test]
fn two_live_tenants_same_session_do_not_share_git_authority() {
    let relay = Relay::default();
    let credentials = || relay.open(envelope().to_string().as_bytes()).unwrap().1;
    let (a, mut alice) = workspace("a", "chat", u64::MAX);
    let (_b, mut bob) = workspace("aa", "chat", u64::MAX);
    let (_c, sibling) = workspace("a", "chat2", u64::MAX);
    let (_d, mut next) = workspace("a", "chat", u64::MAX);
    let (_e, mut expired) = workspace("a", "chat", 0);
    let _first = credentials().bind(&mut alice);
    let _second = credentials().bind(&mut bob);
    let _expired = credentials().bind(&mut expired);
    let one = alice.github_guest(GUEST);
    let two = bob.github_guest(OTHER);
    let mut text = "git status".to_owned();
    next.github = alice.github.clone(); // same account, session and login bytes, different HTTP turn
    for (client, guest) in [
        (&alice, &two),
        (&bob, &one),
        (&alice, &sibling.github_guest(GUEST)),
        (&next, &one),
        (&expired, &one),
    ] {
        assert!(client.github_command(guest, &mut text).is_none());
        assert_eq!(text, "git status");
    }
    let first = alice.github_command(&one, &mut text).unwrap();
    let second = bob.github_command(&two, &mut String::new()).unwrap();
    assert!(relay.admit(first.id, Some(OTHER)).is_none());
    assert!(relay.admit(second.id, Some(GUEST)).is_none());
    let pending = relay.admit(first.id, Some(GUEST)).unwrap();
    let check = || pending.access(&relay.commands.lock().unwrap()).is_some();
    assert!(check());
    drop(a); // HTTP lifetime overrides even a still-held Git link and active command
    assert!(!check());
    assert!(relay.admit(second.id, Some(OTHER)).is_some());
    drop(first);
    assert_eq!(relay.commands.lock().unwrap().len(), 1);
    drop(second);
    assert!(relay.commands.lock().unwrap().is_empty());
}

#[tokio::test]
async fn retiring_a_command_during_upload_never_contacts_upstream() -> Result<()> {
    let root = tempfile::tempdir()?;
    let upstream = TcpListener::bind("127.0.0.1:0").await?;
    let relay = Relay {
        upstream: Some(upstream.local_addr()?),
        ..Default::default()
    };
    let addr = listener(root.path(), relay.clone()).await;
    let (_account, access, guest) =
        linked(relay.open(envelope().to_string().as_bytes()).unwrap().1);
    let issue = || {
        access
            .configure(&guest, &mut String::new(), "https://runtime.jcode.sh")
            .unwrap()
    };
    let ticket = issue();
    let pending = relay.admit(ticket.id, Some(GUEST)).unwrap();
    let mut socket = BufReader::new(TcpStream::connect(addr).await?);
    let request = format!(
        "POST {PREFIX}owner/my-repo.git/git-receive-pack HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {TICKET}{}\r\nX-Forwarded-For: {GUEST}\r\nExpect: 100-continue\r\nContent-Type: application/x-git-receive-pack-request\r\nContent-Length: 4\r\n\r\n",
        ticket.id.simple()
    );
    socket.get_mut().write_all(request.as_bytes()).await?;
    let mut start = [0; b"HTTP/1.1 100 Continue\r\n\r\n".len()];
    timeout(Duration::from_secs(3), socket.read_exact(&mut start)).await??;
    assert_eq!(&start, b"HTTP/1.1 100 Continue\r\n\r\n");
    drop(ticket);
    let mut replacement = issue();
    // Simulate reuse of an ID with the same owner, session and guest. Even
    // this must not authorize an upload admitted under the retired command.
    {
        let mut table = relay.commands.lock().unwrap();
        let entry = table.remove(&replacement.id).unwrap();
        replacement.id = pending.id;
        table.insert(pending.id, entry);
        assert!(pending.access(&table).is_none());
    }
    assert!(relay.admit(replacement.id, Some(GUEST)).is_some());
    socket.get_mut().write_all(b"0000").await?;
    let mut response = String::new();
    timeout(Duration::from_secs(3), socket.read_to_string(&mut response)).await??;
    assert!(response.starts_with("HTTP/1.1 502"));
    assert!(!response.contains(TOKEN) && !response.contains(TICKET));
    assert!(
        timeout(Duration::from_millis(30), upstream.accept())
            .await
            .is_err()
    );
    Ok(())
}

#[cfg(target_os = "linux")]
mod git;
