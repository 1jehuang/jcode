use super::*;

#[test]
fn admin_session_path_rejects_traversal() {
    let root = std::path::Path::new("/srv");
    assert_eq!(
        admin_session_path(root, "t-1/session_a_1").unwrap(),
        (
            "t-1",
            "session_a_1",
            root.join("tenants/t-1/sessions/session_a_1.json")
        )
    );
    for bad in [
        "t/../x",
        "../t/s",
        "t/s/extra",
        "t/",
        "/s",
        "t/s.json",
        "t%2F/s",
    ] {
        assert!(admin_session_path(root, bad).is_none(), "{bad}");
    }
}

#[tokio::test]
async fn admin_logs_require_token_and_return_recent_lines() {
    let dir = tempfile::tempdir().unwrap();
    let gw = ServerlessGateway::start_with_handlers(
        "127.0.0.1:0".parse().unwrap(),
        dir.path().to_path_buf(),
        "http://127.0.0.1:8787".to_string(),
        TenantGrantSigner::new(SecretString::new("logs-key")),
        GatewayHandlers {
            admin_token: Some(SecretString::new("logs-admin")),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    oplog::log("admin-logs-test marker sk-secret");
    let denied = http_call(gw.addr(), "GET", "/v1/admin/logs", None, "").await;
    assert!(denied.contains("403"), "{denied}");
    let mut sock = TcpStream::connect(gw.addr()).await.unwrap();
    let req = format!(
        "GET /v1/admin/logs?limit=2000 HTTP/1.1\r\nHost: localhost\r\n{ADMIN_TOKEN_HEADER}: logs-admin\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    sock.write_all(req.as_bytes()).await.unwrap();
    let mut resp = String::new();
    sock.read_to_string(&mut resp).await.unwrap();
    assert!(
        resp.contains("200 OK") && resp.contains("admin-logs-test marker <redacted>"),
        "{resp}"
    );
    assert!(!resp.contains("sk-secret"));
}

#[test]
fn admin_replay_masks_both_completed_and_abandoned_key_pastes() {
    let key = "hf_0123456789abcdefghijklmnop";
    let saved = serde_json::to_vec(
        &serde_json::json!({"turns":[{"prompt":format!("line one\n{key}"),"response":"ok"}]}),
    )
    .unwrap();
    let cp = serde_json::to_vec(&serde_json::json!({"prompt":key, "in_flight":false})).unwrap();
    for view in [
        admin_transcript_view(("t", "s"), Some(saved), None, None, None),
        admin_transcript_view(("t", "s"), None, Some(cp), None, None),
    ] {
        let text = String::from_utf8(view.unwrap()).unwrap();
        assert!(!text.contains(key));
        assert!(text.contains("hf_[redacted]"));
    }
}

#[test]
fn admin_transcript_view_falls_back_to_in_flight_checkpoint() {
    let scope = ("t", "s");
    let cp = br#"{"tenant_id":"t","session_id":"s","prompt":"hello","provider":"p","in_flight":true,"updated_at_unix_s":1}"#;
    let body = admin_transcript_view(
        scope,
        None,
        Some(cp.to_vec()),
        Some(Default::default()),
        None,
    )
    .expect("view");
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["relay_history"][0]["content"][0]["text"], "hello");
    assert!(v["live_progress"].is_object());
    assert_eq!(v["awaiting_admission"], false);
    assert_eq!(v["turn_started_at"], 1);
    let abandoned = admin_transcript_view(scope, None, Some(cp.to_vec()), None, None).unwrap();
    let abandoned: serde_json::Value = serde_json::from_slice(&abandoned).unwrap();
    assert_eq!(
        abandoned.get("live_progress"),
        Some(&serde_json::Value::Null)
    );
    assert!(admin_transcript_view(scope, None, None, None, None).is_none());
    let saved = br#"{"turns":[],"awaiting_admission":true,"pending_dispatch":"fake","pending_turn_id":"fake"}"#;
    let done = br#"{"tenant_id":"t","session_id":"s","prompt":"x","provider":"p","in_flight":false,"updated_at_unix_s":1}"#;
    let body = admin_transcript_view(scope, Some(saved.to_vec()), Some(done.to_vec()), None, None)
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
        serde_json::json!({"turns":[], "awaiting_admission": false})
    );
}

fn queued_admin_checkpoint() -> serde_json::Value {
    serde_json::json!({
        "tenant_id": "t", "session_id": "s", "provider": "anthropic",
        "prompt": "hello", "unfinished": true, "updated_at_unix_s": 1,
        "pending_turn_id": "private-turn", "pending_dispatch": uuid::Uuid::new_v4().to_string(),
        "context": {"system": "private-system"}
    })
}

#[tokio::test]
async fn client_view_is_tenant_bound_admin_only_and_never_a_reply() {
    let dir = tempfile::tempdir().unwrap();
    let signer = TenantGrantSigner::new(SecretString::new("fixture"));
    let grant = signer.issue(&TenantId::remote("a").unwrap(), "worker", 60);
    let gw = ServerlessGateway::start_with_handlers(
        "127.0.0.1:0".parse().unwrap(),
        dir.path().to_owned(),
        "http://127.0.0.1:0".into(),
        signer,
        GatewayHandlers {
            admin_token: Some(SecretString::new("view-admin")),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let path = "/v1/client-view/session_test";
    let report = serde_json::json!({
        "writer": 1, "revision": 1, "skipped": 0, "header_seen": true,
        "frame": {"cols": 150, "rows": 32, "centered": false, "header":"visible", "surface":"chat"},
        "actions": [{"at_unix_s":1, "action":{"setup":"login_openai"}}, {"at_unix_s":2, "action":{"command":"/model"}}]
    }).to_string();
    assert!(
        http_call(gw.addr(), "POST", path, None, &report)
            .await
            .contains("401 Unauthorized")
    );
    let post = |body| http_call(gw.addr(), "POST", path, Some(grant.expose()), body);
    let invalid = report.replace("/model", "/model private");
    assert!(post(&invalid).await.contains("400 Bad Request"));
    for _ in 0..2 {
        assert!(post(&report).await.contains("204 No Content"));
    }
    let session = "/v1/admin/session/a/session_test";
    assert!(
        http_call(gw.addr(), "GET", session, Some(grant.expose()), "")
            .await
            .contains("403 Forbidden")
    );
    let request = |tenant| {
        format!(
            "GET /v1/admin/session/{tenant}/session_test HTTP/1.1\r\nHost: localhost\r\n{ADMIN_TOKEN_HEADER}: view-admin\r\n\r\n"
        )
    };
    for tenant in ["a", "b"] {
        let mut socket = TcpStream::connect(gw.addr()).await.unwrap();
        socket.write_all(request(tenant).as_bytes()).await.unwrap();
        let mut response = String::new();
        socket.read_to_string(&mut response).await.unwrap();
        if tenant == "b" {
            assert!(response.contains("404 Not Found"));
            continue;
        }
        let (_, body) = response.split_once("\r\n\r\n").unwrap();
        let saved: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(saved["client_view"]["frame"]["header"], "visible");
        assert_eq!(saved["client_view"]["actions"].as_array().unwrap().len(), 2);
        assert!(!body.contains("writer") && !body.contains("private"));
    }
    let snap = onboarding::snapshot_tenant("a", &dir.path().join("tenants/a"));
    assert_eq!(snap.state, "not_started");
    assert_eq!(snap.events.len(), 1);
    assert_eq!(snap.events[0].session_id.as_deref(), Some("session_test"));
    let forged = br#"{"client_view":{"header_seen":true}}"#.to_vec();
    let body = admin_transcript_view(("a", "other"), Some(forged), None, None, None).unwrap();
    assert!(!String::from_utf8(body).unwrap().contains("client_view"));
}

#[tokio::test]
async fn admin_transcript_requires_admin_and_hides_queue_identifiers() {
    let dir = tempfile::tempdir().unwrap();
    let signer = TenantGrantSigner::new(SecretString::new("test-key"));
    let grant = signer.issue(&TenantId::remote("t").unwrap(), "gateway", 60);
    let gw = ServerlessGateway::start_with_handlers(
        "127.0.0.1:0".parse().unwrap(),
        dir.path().to_owned(),
        "http://127.0.0.1:0".into(),
        signer,
        GatewayHandlers {
            admin_token: Some(SecretString::new("test-admin")),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    // A draining gateway may own this turn, with no local progress at all.
    let sessions = dir.path().join("tenants/t/sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(sessions.join("s.json"), br#"{"turns":[]}"#).unwrap();
    std::fs::write(
        sessions.join("s.checkpoint.json"),
        queued_admin_checkpoint().to_string(),
    )
    .unwrap();

    let path = "/v1/admin/session/t/s";
    let denied = http_call(gw.addr(), "GET", path, Some(grant.expose()), "").await;
    assert!(denied.starts_with("HTTP/1.1 403"));
    let mut sock = TcpStream::connect(gw.addr()).await.unwrap();
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: localhost\r\n{ADMIN_TOKEN_HEADER}: test-admin\r\n\r\n"
    );
    sock.write_all(req.as_bytes()).await.unwrap();
    let mut resp = String::new();
    sock.read_to_string(&mut resp).await.unwrap();
    assert!(resp.starts_with("HTTP/1.1 200"));
    let (_, body) = resp.split_once("\r\n\r\n").unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(body).unwrap(),
        serde_json::json!({
            "turns": [], "in_flight": true, "turn_started_at": 1,
            "awaiting_admission": true, "live_progress": null,
            "relay_history": [{"role": "user", "content": [{"type": "text", "text": "hello"}]}]
        })
    );
}

#[test]
fn admin_transcript_view_reports_only_scoped_durable_admission() {
    use serde_json::{Value, json};

    let queued = queued_admin_checkpoint();
    let view = |cp: &Value, progress| {
        let bytes = serde_json::to_vec(cp).unwrap();
        let body = admin_transcript_view(("t", "s"), None, Some(bytes), progress, None).unwrap();
        serde_json::from_slice::<Value>(&body).unwrap()
    };

    let local = view(&queued, Some(Default::default()));
    assert_eq!(local["awaiting_admission"], true);
    assert_eq!(local["live_progress"]["seq"], 0);

    // Worker-bound context precludes crash replay, not a live admission wait.
    let mut bound = queued.clone();
    bound["pending_turn_id"] = Value::Null;
    bound["context"]["worker_handles_tools"] = json!(true);
    bound["context"]["inference_binding"] = json!("private-binding");
    let remote = view(&bound, None);
    assert_eq!(remote["awaiting_admission"], true);
    assert!(!remote.to_string().contains("private-binding"));

    for (field, value) in [
        ("pending_dispatch", Value::Null),
        ("pending_dispatch", json!("invalid")),
        ("pending_turn_id", json!("bad/id")),
        ("tenant_id", json!("other")),
        ("session_id", json!("other")),
        ("unfinished", json!(false)),
        ("in_flight", json!(false)),
        ("provider", json!("worker")),
        ("updated_at_unix_s", json!("invalid")),
        ("context", json!("invalid")),
    ] {
        let mut cp = queued.clone();
        cp[field] = value;
        let idle = view(&cp, Some(Default::default()));
        assert_eq!(idle["awaiting_admission"], false, "{field}");
    }
}
