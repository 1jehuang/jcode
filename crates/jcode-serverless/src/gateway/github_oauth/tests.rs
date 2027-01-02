use super::*;
use crate::gateway::{GatewayHandlers, GatewayMetrics, TenantGrantSigner, handle_request};
use serde_json::{Value, json};
use std::{net::SocketAddr, sync::Mutex, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    net::TcpListener,
    time::timeout,
};

const ID: &str = "ExampleClient1234567";
const PRIVATE: &str = "synthetic_client_fixture_do_not_echo";
const ACCOUNT: &str = "Authorization: Bearer account-fixture\r\n";
const ACCESS: &str = "gho_example_access_fixture_only";
const REFRESH: &str = "ghr_example_refresh_fixture_only";
const GITHUB_ISS: &str = "https%3A%2F%2Fgithub.com%2Flogin%2Foauth";

fn grant() -> Value {
    json!({"token_type":"bearer", "access_token":ACCESS, "scope":"repo,workflow", "refresh_token":REFRESH,
        "expires_in":28800, "refresh_token_expires_in":15897600})
}

fn authorize() -> Value {
    json!({"client_id":ID,"code":"fixture_code", "code_verifier":"x".repeat(43)})
}

#[test]
fn callback_only_forwards_the_two_unambiguous_opaque_fields() {
    let state = "a".repeat(43);
    let route = format!("jcode://github/callback?state={state}");
    let bounce = |fields: &str| mobile_redirect(&format!("{fields}&state={state}"));
    assert_eq!(
        bounce("code=fixture_1"),
        Some(format!("{route}&code=fixture_1"))
    );
    for issuer in [
        GITHUB_ISS,
        "https://github.com/login/oauth",
        "https%3a%2f%2fgithub.com%2flogin%2foauth",
    ] {
        assert_eq!(
            bounce(&format!("iss={issuer}&code=fixture_1")),
            Some(format!("{route}&code=fixture_1"))
        );
        assert_eq!(
            bounce(&format!("error=access_denied&iss={issuer}")),
            Some(format!("{route}&error=access_denied"))
        );
    }
    assert_eq!(
        bounce("error=access_denied&error_description=x%20y&error_uri=https://other.invalid"),
        Some(format!("{route}&error=access_denied"))
    );
    for bad in [
        "code=short",
        "code=x%0d%0aLocation:y",
        "code=abcdefgh&code=ijklmnop",
        "code=abcdefgh&state=alt",
        "code=abcdefgh&next=https://bad.invalid",
        "code=abcdefgh&iss=",
        "code=abcdefgh&iss=https://other.invalid/login/oauth",
        "code=abcdefgh&iss=https://github.com/login/oauth/",
        "code=abcdefgh&iss=https://github.com/login/oauth%26code%3Dother",
        "code=abcdefgh&iss=https%253A%252F%252Fgithub.com%252Flogin%252Foauth",
        "code=abcdefgh&iss=https://github.com/login/oauth&iss=https://github.com/login/oauth",
        "error=access_denied&iss=https://other.invalid",
        "code=abcdefgh&error=access_denied",
        "access_token=abcdefgh",
        "error=unknown",
        "error=access_denied&error=access_denied",
    ] {
        assert!(bounce(bad).is_none());
    }
    assert!(mobile_redirect("code=abcdefgh").is_none());
    assert!(mobile_redirect(&format!("code=abcdefgh&state={state}z")).is_none());
}

#[test]
fn authorization_and_refresh_cannot_override_the_application_or_relay_credentials() {
    let accepted = |value: Value| Request::parse(value.to_string().as_bytes(), ID).is_some();
    assert!(accepted(authorize()));
    assert!(accepted(json!({"client_id":ID, "refresh_token":REFRESH})));
    for (field, value) in [
        ("code_verifier", "short"),
        ("client_id", "another"),
        ("refresh_token", REFRESH),
        ("redirect_uri", "https://other.invalid"),
        ("client_secret", "invalid"),
        ("scope", "admin:org"),
    ] {
        let mut req = authorize();
        req[field] = json!(value);
        assert!(!accepted(req));
    }
    for invalid in ["ghr_short", ACCESS, "github_pat_old_example_fixture_cred"] {
        assert!(!accepted(json!({"client_id":ID, "refresh_token":invalid})));
    }
    let duplicate =
        format!(r#"{{"client_id":"{ID}","client_id":"{ID}","refresh_token":"{REFRESH}"}}"#);
    assert!(Request::parse(duplicate.as_bytes(), ID).is_none());
    assert!(Broker::configured(b"{}").is_none());
    assert!(
        Broker::configured(
            json!({"client_id":ID,"client_secret":"short"})
                .to_string()
                .as_bytes()
        )
        .is_none()
    );
    let mut len = None;
    assert!(record_header(&mut len, "content-length", "4096"));
    assert!(!record_header(&mut len, "content-length", "4096"));
    for (key, value) in [
        ("content-length", "4097"),
        ("content-length", "a"),
        ("transfer-encoding", "chunked"),
        ("upgrade", "websocket"),
    ] {
        assert!(!record_header(&mut None, key, value));
    }
}

#[test]
fn only_valid_expiring_grants_with_exact_permissions_leave_the_broker() {
    for scope in ["workflow,repo", "repo workflow offline_access"] {
        let mut valid = grant();
        valid["scope"] = json!(scope);
        let result = token_response(valid.to_string().as_bytes(), true).unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&result).unwrap(), valid);
    }
    for (field, value) in [
        ("token_type", json!("Basic")),
        ("access_token", json!(REFRESH)),
        ("refresh_token", json!(ACCESS)),
        ("expires_in", json!(0)),
        ("refresh_token_expires_in", json!(u64::MAX)),
        ("scope", json!("repo,workflow,delete_repo")),
        ("scope", json!("repo")),
        ("scope", json!("public_repo,workflow")),
    ] {
        let mut bad = grant();
        bad[field] = value;
        assert!(token_response(bad.to_string().as_bytes(), true).is_err());
    }
    for (error, status) in [
        ("bad_verification_code", BAD),
        ("bad_refresh_token", BAD),
        ("invalid_grant", BAD),
        ("incorrect_client_credentials", UNAVAILABLE),
        ("server_error", UNAVAILABLE),
    ] {
        let response = json!({"error":error,"error_description":PRIVATE}).to_string();
        assert_eq!(
            token_response(response.as_bytes(), true).unwrap_err(),
            status
        );
    }
    assert!(token_response(grant().to_string().as_bytes(), false).is_err());
}

async fn listen(root: &std::path::Path, upstream: Option<SocketAddr>) -> SocketAddr {
    let incoming = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = incoming.local_addr().unwrap();
    let mut metrics = GatewayMetrics::new(String::new(), root.into());
    if let Some(upstream) = upstream {
        let mut broker = Broker::configured(
            json!({"client_id":ID,"client_secret":PRIVATE})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
        broker.upstream = upstream;
        metrics.github_oauth = Some(Arc::new(broker));
    }
    let metrics = Arc::new(Mutex::new(metrics));
    let handlers = GatewayHandlers {
        account_verifier: Some(Arc::new(|account| {
            Box::pin(async move {
                anyhow::ensure!(account == "account-fixture");
                Ok(TenantId::remote("fixture")?)
            })
        })),
        ..Default::default()
    };
    let root = root.to_path_buf();
    tokio::spawn(async move {
        while let Ok((stream, _)) = incoming.accept().await {
            tokio::spawn(handle_request(
                stream,
                root.clone(),
                String::new(),
                TenantGrantSigner::new(SecretString::new("test")),
                handlers.clone(),
                metrics.clone(),
            ));
        }
    });
    addr
}

async fn submit(addr: SocketAddr, path: &str, auth: &str, data: Option<Value>) -> String {
    let method = if data.is_none() { "GET" } else { "POST" };
    let body = data.map(|v| v.to_string()).unwrap_or_default();
    let mut sock = TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\n{auth}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    sock.write_all(req.as_bytes()).await.unwrap();
    let mut output = String::new();
    timeout(Duration::from_secs(4), sock.read_to_string(&mut output))
        .await
        .unwrap()
        .unwrap();
    assert!(!output.contains(PRIVATE) && !output.contains("account-fixture"));
    output
}

#[tokio::test]
async fn browser_callback_consumes_github_issuer_and_never_echoes_a_failed_return() {
    let temp = tempfile::tempdir().unwrap();
    let on = listen(temp.path(), Some(([127, 0, 0, 1], 0).into())).await;
    let off = listen(temp.path(), None).await;
    let state = "a".repeat(43);
    let path = format!("/v1/mobile/github/callback?code=fixture_1&state={state}&iss={GITHUB_ISS}");
    let reply = submit(on, &path, "", None).await;
    assert!(reply.starts_with("HTTP/1.1 302"));
    let locations: Vec<_> = reply
        .lines()
        .filter_map(|line| line.strip_prefix("Location: "))
        .collect();
    assert_eq!(
        locations,
        [format!(
            "jcode://github/callback?state={state}&code=fixture_1"
        )]
    );
    assert!(!reply.contains(GITHUB_ISS));
    assert!(reply.ends_with("\r\n\r\n"));
    for (addr, target, status) in [
        (on, path.replace(GITHUB_ISS, "other.invalid"), 400),
        (on, "/v1/mobile/github/callback".into(), 400),
        (off, path, 503),
    ] {
        let reply = submit(addr, &target, "", None).await;
        assert!(reply.starts_with(&format!("HTTP/1.1 {status}")));
        assert!(reply.contains("Content-Type: text/html"));
        assert!(reply.contains("Cache-Control: no-store"));
        assert!(reply.contains("Referrer-Policy: no-referrer"));
        assert!(reply.contains("Connect GitHub"));
        // Only the stylesheet embedded in the static retry page is permitted.
        use base64::Engine;
        use sha2::{Digest, Sha256};
        let style = reply
            .split_once("<style>")
            .unwrap()
            .1
            .split_once("</style>")
            .unwrap()
            .0;
        let digest = base64::engine::general_purpose::STANDARD.encode(Sha256::digest(style));
        assert!(reply.contains(&format!("style-src 'sha256-{digest}';")));
        for private in [
            "Location:",
            "other.invalid",
            "fixture_1",
            GITHUB_ISS,
            &state,
        ] {
            assert!(!reply.contains(private));
        }
    }
}

#[tokio::test]
async fn gateway_returns_only_public_config_and_requires_a_verified_account_for_exchange() {
    let temp = tempfile::tempdir().unwrap();
    let off = listen(temp.path(), None).await;
    let unavailable = submit(off, CONFIG, "", None).await;
    assert!(unavailable.starts_with("HTTP/1.1 503"));
    assert!(unavailable.contains("Content-Type: application/json"));
    assert!(unavailable.ends_with("\r\n\r\n{}"));
    let github = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listen(temp.path(), Some(github.local_addr().unwrap())).await;
    let config = submit(addr, CONFIG, "", None).await;
    assert!(config.starts_with("HTTP/1.1 200") && config.contains("Cache-Control: no-store"));
    assert_eq!(
        config.split_once("\r\n\r\n").unwrap().1,
        json!({"client_id":ID}).to_string()
    );
    let callback = format!("{CALLBACK}?code=abcdefgh&state={}", "x".repeat(43));
    let reply = submit(addr, &callback, "", None).await;
    assert!(
        reply.starts_with("HTTP/1.1 302")
            && reply.contains("Location: jcode://github/callback?state=")
            && reply.contains("Referrer-Policy: no-referrer")
    );
    for auth in ["", "Authorization: Bearer invalid\r\n"] {
        assert!(
            submit(addr, TOKEN, auth, Some(authorize()))
                .await
                .starts_with("HTTP/1.1 401")
        );
    }
    assert!(
        submit(addr, TOKEN, ACCOUNT, Some(json!({})))
            .await
            .starts_with("HTTP/1.1 400")
    );
    assert!(
        timeout(Duration::from_millis(40), github.accept())
            .await
            .is_err()
    );
}

async fn upstream(gh: &TcpListener, status: &str, body: String) -> String {
    let (mut sock, _) = timeout(Duration::from_secs(4), gh.accept())
        .await
        .unwrap()
        .unwrap();
    let mut reader = BufReader::new(&mut sock);
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        assert_ne!(reader.read_line(&mut headers).await.unwrap(), 0);
    }
    assert!(headers.starts_with("POST /login/oauth/access_token HTTP/1.1\r\n"));
    assert!(!headers.contains("account-fixture") && !headers.contains(PRIVATE));
    let n = headers
        .to_ascii_lowercase()
        .lines()
        .find_map(|l| {
            l.strip_prefix("content-length: ")
                .and_then(|s| s.parse::<usize>().ok())
        })
        .unwrap();
    let mut form = vec![0; n];
    reader.read_exact(&mut form).await.unwrap();
    let reply = format!(
        "HTTP/1.1 {status}\r\nLocation: http://{}/bad\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        gh.local_addr().unwrap(),
        body.len()
    );
    sock.write_all(reply.as_bytes()).await.unwrap();
    String::from_utf8(form).unwrap()
}

#[tokio::test]
async fn real_http_parser_brokers_code_and_refresh_without_following_redirects_or_exposing_errors()
{
    let temp = tempfile::tempdir().unwrap();
    let gh = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listen(temp.path(), Some(gh.local_addr().unwrap())).await;
    for refresh in [false, true] {
        let request = if refresh {
            json!({"client_id":ID,"refresh_token":REFRESH})
        } else {
            authorize()
        };
        let mut response = grant();
        response["private"] = json!(PRIVATE);
        let (reply, form) = tokio::join!(
            submit(addr, TOKEN, ACCOUNT, Some(request)),
            upstream(&gh, "200 OK", response.to_string())
        );
        assert!(reply.starts_with("HTTP/1.1 200") && reply.contains("Cache-Control: no-store"));
        assert_eq!(
            serde_json::from_str::<Value>(reply.split_once("\r\n\r\n").unwrap().1).unwrap(),
            grant()
        );
        assert!(
            form.contains(&format!("client_secret={PRIVATE}")) && !form.contains("account-fixture")
        );
        assert_eq!(form.contains("code_verifier="), !refresh);
        assert_eq!(
            form.contains(
                "redirect_uri=https%3A%2F%2Fruntime.jcode.sh%2Fv1%2Fmobile%2Fgithub%2Fcallback"
            ),
            !refresh
        );
        assert_eq!(form.contains("grant_type=refresh_token"), refresh);
        assert_eq!(form.contains(REFRESH), refresh);
    }
    for (status, body, expected) in [
        ("302 Found", grant().to_string(), 503),
        (
            "200 OK",
            json!({"error":"bad_verification_code","error_description":PRIVATE}).to_string(),
            400,
        ),
        ("200 OK", PRIVATE.repeat(800), 503),
    ] {
        let (reply, _) = tokio::join!(
            submit(addr, TOKEN, ACCOUNT, Some(authorize())),
            upstream(&gh, status, body)
        );
        assert!(
            reply.starts_with(&format!("HTTP/1.1 {expected}")) && reply.ends_with("\r\n\r\n{}")
        );
    }
    assert!(
        timeout(Duration::from_millis(40), gh.accept())
            .await
            .is_err()
    );
}
