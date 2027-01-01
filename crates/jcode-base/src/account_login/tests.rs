use super::*;
use std::io::{Read, Write};

const DEVICE: &str = r#"{"device_code":"fixture-device-secret","flow_id":"public-flow","verification_uri":"https://jcode.sh/account","verification_uri_complete":"https://jcode.sh/account?flow=public-flow","expires_in":600,"interval":3}"#;
const APPROVED: &str = r#"{"api_key":"fixture-account-secret","account_id":"acct_fixture","email":"fixture@example.invalid","tier":"none","status":"inactive"}"#;

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

fn server(
    responses: Vec<(u16, &'static str, String)>,
) -> (String, std::sync::mpsc::Receiver<String>) {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for (status, headers, body) in responses {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            loop {
                let mut buf = [0; 4096];
                let n = stream.read(&mut buf).unwrap();
                assert_ne!(n, 0);
                request.extend_from_slice(&buf[..n]);
                if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&request[..end]);
                    let len = head
                        .lines()
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if request.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            tx.send(String::from_utf8(request).unwrap()).unwrap();
            write!(stream, "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    (base, rx)
}

#[tokio::test]
async fn account_only_start_and_approval_use_expected_wire_contract() {
    let (base, requests) = server(vec![(200, "", DEVICE.into()), (200, "", APPROVED.into())]);
    let client = client();
    let flow = start_with_api_base(&client, &base).await.unwrap();
    assert_eq!(flow.auth_url(), "https://jcode.sh/account?flow=public-flow");
    assert_eq!(flow.interval(), Duration::from_secs(3));
    assert_eq!(flow.expires_in(), Duration::from_secs(600));
    assert!(!flow.is_expired());
    let request = requests.recv().unwrap();
    assert!(request.starts_with("POST /v1/auth/device "));
    let body: serde_json::Value =
        serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(body, serde_json::json!({"client_name":"jcode-cli"}));
    assert!(!format!("{flow:?}").contains("fixture-device-secret"));
    let result = poll(&client, &flow).await.unwrap();
    assert!(!format!("{result:?}").contains("fixture-account-secret"));
    let LoginPoll::Approved(approved) = result else {
        panic!("not approved")
    };
    assert_eq!(approved.email, "fixture@example.invalid");
    assert_eq!(approved.status, "inactive");
    let request = requests.recv().unwrap();
    assert!(request.starts_with("POST /v1/auth/token "));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(request.split_once("\r\n\r\n").unwrap().1)
            .unwrap(),
        serde_json::json!({"device_code":"fixture-device-secret"})
    );
    // Exactly two requests. No /me, provider selection, or checkout follows approval.
    assert!(requests.recv().is_err());
}

#[tokio::test]
async fn pending_slowdown_denial_and_expiry_are_separate_results() {
    let (base, requests) = server(vec![
        (200, "", DEVICE.into()),
        (428, "", "{}".into()),
        (429, "Retry-After: 12\r\n", "{}".into()),
        (429, "", "{}".into()),
        (403, "", r#"{"error":"access_denied"}"#.into()),
        (400, "", r#"{"error":"expired_token"}"#.into()),
    ]);
    let client = client();
    let mut flow = start_with_api_base(&client, &base).await.unwrap();
    assert!(matches!(
        poll(&client, &flow).await.unwrap(),
        LoginPoll::Pending
    ));
    assert!(
        matches!(poll(&client, &flow).await.unwrap(), LoginPoll::SlowDown { retry_after } if retry_after == Duration::from_secs(12))
    );
    assert!(
        matches!(poll(&client, &flow).await.unwrap(), LoginPoll::SlowDown { retry_after } if retry_after == Duration::from_secs(8))
    );
    assert!(matches!(
        poll(&client, &flow).await.unwrap(),
        LoginPoll::Denied
    ));
    assert!(matches!(
        poll(&client, &flow).await.unwrap(),
        LoginPoll::Expired
    ));
    flow.expires_in = Duration::ZERO;
    assert!(matches!(
        poll(&client, &flow).await.unwrap(),
        LoginPoll::Expired
    ));
    assert_eq!(requests.iter().count(), 6); // Local expiry makes no HTTP request.
}

#[test]
fn rejects_unsafe_browser_urls() {
    for url in [
        "http://jcode.sh/account?flow=public-flow",
        "https://evil.invalid/account?flow=public-flow",
        "https://jcode.sh@evil.invalid/account?flow=public-flow",
        "https://user:secret@jcode.sh/account?flow=public-flow",
        "https://jcode.sh:444/account?flow=public-flow",
        "https://jcode.sh/checkout?flow=public-flow",
        "https://jcode.sh/account?flow=public-flow&api_key=secret",
        "https://jcode.sh/account?flow=public-flow#secret",
        "https://jcode.sh/account?flow=bad%0Avalue",
        "https://jcode.sh/account?flow=a",
        "https://jcode.sh/account",
    ] {
        assert_eq!(
            public_auth_url(url).unwrap_err(),
            AccountLoginError::InvalidResponse
        );
    }
}

#[tokio::test]
async fn malicious_error_bodies_and_malformed_responses_are_redacted() {
    for (status, body) in [
        (500, r#"{"error":"fixture-account-secret"}"#),
        (200, "fixture-account-secret"),
        (
            200,
            r#"{"device_code":"fixture-account-secret","verification_uri_complete":"https://evil.invalid/secret"}"#,
        ),
    ] {
        let (base, _requests) = server(vec![(status, "", body.into())]);
        let error = start_with_api_base(&client(), &base).await.unwrap_err();
        assert!(!format!("{error:?} {error}").contains("fixture-account-secret"));
    }
    let error = AccountLoginError::from(AccountApiError::Offline(
        "https://secret@host/?api_key=secret".into(),
    ));
    assert!(!format!("{error:?} {error}").contains("secret"));
    assert!(error.is_temporary());
}

// Restore even on panic. Never inspect the user's credential file or contact a
// deployed endpoint: both local config and network are isolated before helpers.
struct EnvGuard(Vec<(&'static str, Option<std::ffi::OsString>)>);
impl EnvGuard {
    fn new() -> Self {
        let keys = [
            "JCODE_HOME",
            "JCODE_API_KEY",
            "JCODE_API_BASE",
            "JCODE_ACCOUNT_ID",
            "JCODE_ACCOUNT_EMAIL",
            "JCODE_TIER",
            "JCODE_SUBSCRIPTION_ACTIVE",
        ];
        Self(
            keys.into_iter()
                .map(|key| {
                    let old = jcode_env::var_os(key);
                    crate::env::remove_var(key);
                    (key, old)
                })
                .collect(),
        )
    }
}
impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, value) in self.0.drain(..) {
            match value {
                Some(value) => crate::env::set_var(key, value),
                None => crate::env::remove_var(key),
            }
        }
    }
}

#[tokio::test]
async fn subscription_login_supersedes_an_inherited_key_without_pinning_the_new_one() {
    let _lock = crate::storage::lock_test_env();
    let _env = EnvGuard::new();
    let home = tempfile::tempdir().unwrap();
    crate::env::set_var("JCODE_HOME", home.path());
    crate::env::set_var("JCODE_API_KEY", "stale-shell-value");
    let (base, requests) = server(vec![
        (200, "", DEVICE.into()),
        (200, "", APPROVED.into()),
        (200, "", r#"{"account_id":"acct_fixture","email":"fixture@example.invalid","tier":"plus","status":"active"}"#.into()),
    ]);
    crate::env::set_var("JCODE_API_BASE", &base);
    let client = client();
    let flow = start(&client).await.unwrap();
    let LoginPoll::Approved(approved) = poll(&client, &flow).await.unwrap() else {
        panic!("not approved");
    };
    assert_eq!(
        subscription_catalog::configured_api_key().as_deref(),
        Some("stale-shell-value")
    );
    save(&approved).unwrap();
    current_account(&client).await.unwrap().unwrap();
    let request = requests.iter().last().unwrap().to_ascii_lowercase();
    assert!(request.contains("authorization: bearer fixture-account-secret\r\n"));
    assert!(!request.contains("stale-shell-value"));
    assert!(jcode_env::var_os("JCODE_API_KEY").is_none());
}

#[test]
fn subscription_rejection_clears_only_the_matching_login() {
    use subscription_catalog as account;
    let _lock = crate::storage::lock_test_env();
    let _env = EnvGuard::new();
    let home = tempfile::tempdir().unwrap();
    crate::env::set_var("JCODE_HOME", home.path());
    account::persist_account_credentials("fresh", None, None, None).unwrap();
    crate::env::set_var("JCODE_API_KEY", "override");
    assert!(!account::clear_rejected_account_credentials("override").unwrap());
    assert_eq!(account::configured_api_key().as_deref(), Some("override"));
    crate::env::remove_var("JCODE_API_KEY");
    assert!(!account::clear_rejected_account_credentials("old").unwrap());
    assert_eq!(account::configured_api_key().as_deref(), Some("fresh"));
    assert!(account::clear_rejected_account_credentials("fresh").unwrap());
    assert!(!account::has_credentials());
}

#[tokio::test]
async fn explicit_save_and_current_account_are_sandboxed_without_paid_plan() {
    let _lock = crate::storage::lock_test_env();
    let _env = EnvGuard::new();
    let home = tempfile::tempdir().unwrap();
    crate::env::set_var("JCODE_HOME", home.path());
    let client = client();
    assert!(!has_credentials());
    assert!(current_account(&client).await.unwrap().is_none());
    let (base, requests) = server(vec![(200, "", DEVICE.into()), (200, "", APPROVED.into()),
        (200, "", r#"{"account_id":"acct_fixture","email":"fixture@example.invalid","tier":"none","status":"inactive"}"#.into()),
        (401, "", "{}".into())]);
    crate::env::set_var("JCODE_API_BASE", &base);
    let flow = start(&client).await.unwrap();
    let LoginPoll::Approved(approved) = poll(&client, &flow).await.unwrap() else {
        panic!("not approved")
    };
    assert!(!has_credentials()); // Approval is cancellable until explicitly saved.
    save(&approved).unwrap();
    assert!(has_credentials());
    assert!(!subscription_catalog::is_runtime_mode_enabled());
    // Simulate a fresh client's credential lookup: persistence must survive
    // removal of the process values populated while saving the account.
    for key in [
        "JCODE_API_KEY",
        "JCODE_ACCOUNT_ID",
        "JCODE_ACCOUNT_EMAIL",
        "JCODE_TIER",
    ] {
        crate::env::remove_var(key);
    }
    assert!(has_credentials());
    assert_eq!(
        subscription_catalog::configured_api_key().as_deref(),
        Some("fixture-account-secret")
    );
    let path = subscription_catalog::account_credential_path().unwrap();
    assert!(path.starts_with(home.path()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let me = current_account(&client).await.unwrap().unwrap();
    assert_eq!(me.email, "fixture@example.invalid");
    assert!(!me.has_active_paid_plan());
    assert_eq!(
        current_account(&client).await.unwrap_err(),
        AccountLoginError::Unauthorized
    );
    assert!(has_credentials()); // Errors do not silently delete credentials.
    let requests: Vec<_> = requests.iter().collect();
    assert_eq!(requests.len(), 4);
    assert!(requests[2].starts_with("GET /v1/me "));
    assert!(
        requests[2]
            .to_lowercase()
            .contains("authorization: bearer fixture-account-secret")
    );
}

#[tokio::test]
async fn in_flight_poll_is_cancellable_without_a_detached_worker() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let (seen_tx, seen_rx) = tokio::sync::oneshot::channel();
    let peer = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buf = [0; 4096];
        let n = stream.read(&mut buf).await.unwrap();
        assert!(String::from_utf8_lossy(&buf[..n]).starts_with("POST /v1/auth/token "));
        seen_tx.send(()).unwrap();
        // Never approve. Client cancellation must not wait for the 15s timeout.
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\n").await;
        std::future::pending::<()>().await;
    });
    let flow = LoginFlow {
        api_base: base,
        device_code: "fixture-device-secret".into(),
        auth_url: "https://jcode.sh/account?flow=public-flow".into(),
        interval: Duration::from_secs(3),
        expires_in: Duration::from_secs(600),
        started_at: Instant::now(),
    };
    let task = tokio::spawn(async move { poll(&client(), &flow).await });
    tokio::time::timeout(Duration::from_secs(5), seen_rx)
        .await
        .unwrap()
        .unwrap();
    task.abort();
    let error = tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap_err();
    assert!(error.is_cancelled());
    peer.abort();
}

/// Explicit opt-in contract check. No browser, email, account credential read,
/// token approval, or credential persistence occurs. The unapproved flow expires.
#[tokio::test]
#[ignore = "set JCODE_ACCOUNT_TEST_API_BASE to opt into live device start/pending validation"]
async fn deployed_account_start_and_pending_are_compatible() {
    let base = jcode_env::var("JCODE_ACCOUNT_TEST_API_BASE").expect("explicit account API base");
    let client = reqwest::Client::new();
    let flow = start_with_api_base(&client, &base).await.unwrap();
    assert!(flow.auth_url().starts_with("https://"));
    assert!(!flow.is_expired());
    tokio::time::sleep(flow.interval()).await;
    assert!(matches!(
        poll(&client, &flow).await.unwrap(),
        LoginPoll::Pending
    ));
}

#[tokio::test]
async fn email_code_sign_in_uses_expected_wire_contract() {
    let token = "T".repeat(43);
    let started = format!(r#"{{"login_token":"{token}","expires_in":900,"code_length":6}}"#);
    let (base, requests) = server(vec![
        (200, "", started),
        (
            400,
            "",
            r#"{"error":{"code":"invalid_code","message":"no","attempts_remaining":4}}"#.into(),
        ),
        (200, "", APPROVED.into()),
        (
            400,
            "",
            r#"{"error":{"code":"expired_code","message":"no"}}"#.into(),
        ),
    ]);
    let client = client();
    let login = start_email_with_api_base(&client, &base, " Me@Example.com ")
        .await
        .unwrap();
    assert_eq!(login.email(), "me@example.com");
    assert_eq!(login.code_length(), 6);
    assert!(!format!("{login:?}").contains(&token));
    let request = requests.recv().unwrap();
    assert!(request.starts_with("POST /v1/auth/email/start "));
    assert!(request.contains(r#""email":"Me@Example.com""#));
    assert!(request.contains(r#""client_name":"jcode-cli""#));

    match verify_email(&client, &login, "000000").await.unwrap() {
        EmailCodeResult::Incorrect { attempts_remaining } => {
            assert_eq!(attempts_remaining, Some(4))
        }
        other => panic!("unexpected {other:?}"),
    }
    let _ = requests.recv().unwrap();
    match verify_email(&client, &login, "123 456").await.unwrap() {
        EmailCodeResult::Approved(approved) => {
            assert_eq!(approved.email, "fixture@example.invalid")
        }
        other => panic!("unexpected {other:?}"),
    }
    let request = requests.recv().unwrap();
    assert!(request.starts_with("POST /v1/auth/email/verify "));
    assert!(request.contains(r#""code":"123456""#));
    assert!(request.contains(&token));
    assert!(matches!(
        verify_email(&client, &login, "123456").await.unwrap(),
        EmailCodeResult::Expired
    ));
}

#[test]
fn gmail_link_searches_for_our_sender_including_spam() {
    assert_eq!(
        gmail_search_link(" Me@Gmail.com "),
        "https://mail.google.com/mail/?authuser=me%40gmail.com#search/from%3Alogin%40solosystems.dev%20in%3Aanywhere%20newer_than%3A1d"
    );
}

#[test]
fn id_token_proof_requires_matching_unexpired_email() {
    use base64::Engine as _;
    let jwt = |claims: serde_json::Value| {
        let enc = |v: &serde_json::Value| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string())
        };
        format!(
            "{}.{}.sig",
            enc(&serde_json::json!({"alg": "RS256"})),
            enc(&claims)
        )
    };
    let now = chrono::Utc::now().timestamp();
    let good = jwt(serde_json::json!({"email": "A@x.com", "exp": now + 600}));
    assert!(super::id_token_fresh_for(&good, "a@x.com"));
    assert!(!super::id_token_fresh_for(&good, "b@x.com"));
    let stale = jwt(serde_json::json!({"email": "a@x.com", "exp": now - 1}));
    assert!(!super::id_token_fresh_for(&stale, "a@x.com"));
    assert!(!super::id_token_fresh_for("garbage", "a@x.com"));
}
