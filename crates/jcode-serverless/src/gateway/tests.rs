use super::*;

#[path = "sandbox_tests.rs"]
mod sandbox;

#[test]
fn legacy_turn_context_never_grants_automatic_account_rotation() {
    let context: TurnContext = serde_json::from_value(serde_json::json!({
        "route":{"model":"gpt-future","api_method":"openai-oauth@work"}
    }))
    .unwrap();
    assert!(!context.allow_account_failover);
    assert_eq!(context.reasoning_effort, None);
    assert!(context.account_quota.is_empty());
    assert!(
        serde_json::to_value(&context)
            .unwrap()
            .get("account_quota")
            .is_none()
    );
}

#[test]
fn oauth_metadata_roundtrips_through_gateway_without_persistence() {
    let metadata = serde_json::json!({"anthropic#2": {
        "provider":"anthropic", "refresh_token":"private-refresh",
        "expires_at_unix_ms":123456, "account_id":null, "id_token":null
    }});
    let request = serde_json::json!({
        "account_token":"account", "credentials":{"anthropic#2":"access"},
        "routing":{"version":1,"failover_enabled":true,"routes":[]},
        "oauth_credentials":metadata,
    });
    let request: AuthExchangeRequest = serde_json::from_value(request).unwrap();
    let forwarded: serde_json::Value =
        serde_json::from_str(&request.vault_import_payload().unwrap()).unwrap();
    assert_eq!(forwarded["oauth_credentials"], metadata);
    assert_eq!(forwarded["credentials"]["anthropic#2"], "access");
    let mut unbound = request.clone();
    unbound.routing = None;
    assert!(unbound.vault_import_payload().is_err());
    let legacy: AuthExchangeRequest = serde_json::from_value(
        serde_json::json!({"account_token":"account", "credentials":{"openai":"api-key"}}),
    )
    .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&legacy.vault_import_payload().unwrap()).unwrap(),
        serde_json::json!({"openai":"api-key"})
    );
}

#[test]
fn client_version_is_a_bounded_ascii_token() {
    let limit = "a".repeat(64);
    assert_eq!(client_version(&limit), Some(limit.as_str()));
    for invalid in ["", "1 2", "1\t2", "1/2", "版", &"a".repeat(65)] {
        assert_eq!(client_version(invalid), None);
    }
}

#[test]
fn os_allowlist_rejects_unrecognized_or_oversized_values() {
    for invalid in ["", "linux/amd64", "linux\x1b", "Línux", &"a".repeat(128)] {
        assert_eq!(client_os(invalid), None);
    }
}

async fn http_call(
    addr: SocketAddr,
    method: &str,
    path: &str,
    grant: Option<&str>,
    body: &str,
) -> String {
    http_call_with_client_headers(addr, method, path, grant, body, None, None).await
}

async fn http_call_with_client_headers(
    addr: SocketAddr,
    method: &str,
    path: &str,
    grant: Option<&str>,
    body: &str,
    version: Option<&str>,
    os: Option<&str>,
) -> String {
    let mut headers = String::new();
    if let Some(os) = os {
        headers.push_str(&format!("X-Jcode-Client-OS: {os}\r\n"));
    }
    if let Some(v) = version {
        headers.push_str(&format!("X-Jcode-Client-Version: {v}\r\n"));
    }
    http_call_with_headers(addr, method, path, grant, body, &headers).await
}

async fn http_call_with_headers(
    addr: SocketAddr,
    method: &str,
    path: &str,
    grant: Option<&str>,
    body: &str,
    headers: &str,
) -> String {
    let mut sock = TcpStream::connect(addr).await.unwrap();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\n{headers}");
    if let Some(g) = grant {
        req.push_str(&format!("{GRANT_HEADER}: {g}\r\n"));
    }
    req.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ));
    sock.write_all(req.as_bytes()).await.unwrap();
    sock.flush().await.unwrap();
    let mut resp = String::new();
    sock.read_to_string(&mut resp).await.unwrap();
    resp
}

#[tokio::test]
async fn stable_native_cooldown_preserves_the_stop_and_admin_guidance() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let signer = TenantGrantSigner::new(SecretString::new("cooldown-test"));
    let grant = signer.issue(&TenantId::remote("fixture")?, "anthropic", 60);
    let gateway = ServerlessGateway::start_with_handlers(
        "127.0.0.1:0".parse()?,
        tmp.path().to_owned(),
        "http://127.0.0.1:1".into(),
        signer,
        GatewayHandlers {
            turn_executor: Some(Arc::new(|_, _, req| {
                Box::pin(async move {
                    match req.prompt.as_str() {
                        "committed" => LiveVaultSync::capture().worker_dispatched(),
                        "pool" => return Err(VaultRouteError::PoolUnavailable.into()),
                        "unknown" => anyhow::bail!(
                            "hosted turn outcome unknown: {}",
                            VaultRouteError::CoolingDown
                        ),
                        _ => {}
                    }
                    Err(VaultRouteError::CoolingDown.into())
                })
            })),
            ..Default::default()
        },
    )
    .await?;
    let release = "1.11.7+release.632b29e76.au";
    let legacy =
        "turn execution or persistence failed: selected serverless account is cooling down";
    let friendly = "The selected serverless account is cooling down. Check /account for limits and reset times, or choose another login with /model.";
    let mut observed = Vec::new();
    for (index, (version, native, prompt, expected)) in [
        (release, true, "gate", legacy),
        ("1.11.7", true, "gate", legacy),
        ("1.11.70+test", true, "gate", friendly),
        ("1.11.8", true, "gate", friendly),
        (
            "",
            true,
            "# Session Context\nJcode version: v1.11.7",
            friendly,
        ),
        (release, false, "gate", friendly),
        (release, true, "committed", HOSTED_NO_REPLAY),
        (release, true, "unknown", "hosted turn outcome unknown:"),
        (
            release,
            true,
            "pool",
            "None of the accounts enabled for automatic switching",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut headers = format!(
            "{STREAM_TURN_HEADER}: 1\r\n{TURN_ID_HEADER}: {}\r\n{CAPABILITIES_HEADER}: turns.v1,turns.recovery.v1\r\n",
            uuid::Uuid::new_v4()
        );
        if !version.is_empty() {
            headers.push_str(&format!("{CLIENT_VERSION_HEADER}: {version}\r\n"));
        }
        if native {
            headers.push_str("x-jcode-handoff: v1\r\n");
        }
        let session = format!("session_gate_{index}");
        let response = http_call_with_headers(
            gateway.addr(),
            "POST",
            &format!("/v1/sessions/{session}/turn"),
            Some(grant.expose()),
            &serde_json::json!({"prompt":prompt, "provider":"anthropic", "context":{}}).to_string(),
            &headers,
        )
        .await;
        let end: serde_json::Value = serde_json::from_str(
            response
                .lines()
                .rev()
                .find_map(|line| line.strip_prefix("data:"))
                .expect("terminal event"),
        )?;
        assert_eq!(end["type"], "end");
        assert_eq!(
            end["status"],
            if prompt == "unknown" {
                "502 Bad Gateway"
            } else {
                "409 Conflict"
            }
        );
        let body = end["body"].as_str().unwrap();
        if expected == legacy {
            let rows = session_usage::UsageRecords::load(tmp.path()).snapshot(true);
            let row = rows.iter().find(|r| r.session_id == session).unwrap();
            let error = row.last_error.as_ref().unwrap();
            assert_eq!(error.message, format!("409: {friendly}"));
            assert!(error.resolution.is_none());
            observed.push(body.to_owned());
        } else {
            assert!(body.contains(expected), "{index}: {body}");
        }
    }
    assert_eq!(observed, [legacy, legacy]);
    Ok(())
}

#[tokio::test]
async fn resolution_requires_configured_admin_and_matches_the_current_disk_occurrence() {
    let tmp = tempfile::tempdir().unwrap();
    let mut usage = session_usage::UsageRecords::load(tmp.path());
    usage.submitted("tenant", "s", "private", None, None, None);
    usage.served_error("tenant", "s", "502 Bad Gateway", "reason");
    let id = usage.snapshot(true)[0]
        .last_error
        .as_ref()
        .unwrap()
        .occurrence_id
        .clone();
    let signer = TenantGrantSigner::new(SecretString::new("signing-only"));
    let start = |token| {
        ServerlessGateway::start_with_handlers(
            "127.0.0.1:0".parse().unwrap(),
            tmp.path().to_owned(),
            "http://127.0.0.1:1".into(),
            signer.clone(),
            GatewayHandlers {
                admin_token: token,
                ..Default::default()
            },
        )
    };
    let public = start(None).await.unwrap();
    let admin = start(Some(SecretString::new("operator"))).await.unwrap();
    let peer = start(Some(SecretString::new("operator"))).await.unwrap();
    let path = "/v1/admin/error-resolution";
    let header = format!("{ADMIN_TOKEN_HEADER}: operator\r\n");
    let mut body = serde_json::json!({"tenant_id":"tenant", "session_id":"s", "occurrence_id":id,
        "action":{"resolve":"commit abcdef1 verified"}});
    let post = |addr, data: String, h: String| async move {
        http_call_with_headers(addr, "POST", path, None, &data, &h).await
    };
    for (addr, h) in [
        (public.addr(), header.clone()),
        (admin.addr(), String::new()),
        (admin.addr(), format!("{ADMIN_TOKEN_HEADER}: wrong\r\n")),
    ] {
        assert!(
            post(addr, body.to_string(), h)
                .await
                .starts_with("HTTP/1.1 403")
        );
    }
    for data in [
        "{}".into(),
        "x".repeat(2049),
        body.to_string().replace("tenant\"", "../invalid\""),
    ] {
        assert!(
            post(admin.addr(), data, header.clone())
                .await
                .starts_with("HTTP/1.1 400")
        );
    }
    assert!(
        post(admin.addr(), body.to_string(), header.clone())
            .await
            .starts_with("HTTP/1.1 200")
    );
    let status = "/v1/admin/status";
    let response = http_call_with_headers(peer.addr(), "GET", status, None, "", &header).await;
    let snap: GatewayStatusSnapshot =
        serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap();
    let error = snap.session_usage[0].last_error.as_ref().unwrap();
    assert_eq!(error.occurrence_id, id);
    let fixed = error.resolution.as_ref().unwrap();
    assert_eq!(fixed.fix, "commit abcdef1 verified");
    let public_status = http_call(public.addr(), "GET", status, None, "").await;
    assert!(public_status.starts_with("HTTP/1.1 200"));
    for secret in [&id[..], "occurrence_id", "resolution", "abcdef1", "private"] {
        assert!(!public_status.contains(secret));
    }
    body["action"] = serde_json::json!({"reopen":fixed});
    assert!(
        post(peer.addr(), body.to_string(), header.clone())
            .await
            .starts_with("HTTP/1.1 200")
    );
    usage.served_error("tenant", "s", "502 Bad Gateway", "reason");
    body["action"] = serde_json::json!({"resolve":"old id"});
    assert!(
        post(admin.addr(), body.to_string(), header)
            .await
            .starts_with("HTTP/1.1 409")
    );
}

#[tokio::test]
async fn gateway_isolates_tenant_sessions_and_rejects_unauthenticated() {
    let dir = tempfile::tempdir().unwrap();
    let signer = TenantGrantSigner::new(SecretString::new("gateway-test-key"));
    let gw = ServerlessGateway::start(
        "127.0.0.1:0".parse().unwrap(),
        dir.path().to_path_buf(),
        "http://127.0.0.1:8787".to_string(),
        signer.clone(),
    )
    .await
    .unwrap();

    let health = http_call(gw.addr(), "GET", "/health", None, "").await;
    assert!(
        health.contains("200 OK") && health.contains(r#""ok":true"#),
        "{health}"
    );
    assert!(
        health.contains(CAP_EXEC_WORKER_V1) && health.contains(CAP_TURNS_V1),
        "{health}"
    );

    // Self-dev / custom client missing a required capability gets 426 with exact missing list.
    let grant_cap = signer.issue(&TenantId::remote("tenant-cap").unwrap(), "anthropic", 60);
    let mut sock = TcpStream::connect(gw.addr()).await.unwrap();
    let req = format!(
        "POST /v1/sessions/s1/turn HTTP/1.1\r\nHost: localhost\r\n{GRANT_HEADER}: {}\r\n{CAPABILITIES_HEADER}: probe_env.v1\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
        grant_cap.expose()
    );
    sock.write_all(req.as_bytes()).await.unwrap();
    sock.flush().await.unwrap();
    let mut cap_resp = String::new();
    sock.read_to_string(&mut cap_resp).await.unwrap();
    assert!(
        cap_resp.contains("426 Upgrade Required") && cap_resp.contains(CAP_TURNS_V1),
        "{cap_resp}"
    );

    let unauth = http_call(gw.addr(), "GET", "/v1/sessions/s1", None, "").await;
    assert!(unauth.contains("401 Unauthorized"), "{unauth}");

    let grant_a = signer.issue(&TenantId::remote("tenant-a").unwrap(), "gateway", 60);
    let grant_b = signer.issue(&TenantId::remote("tenant-b").unwrap(), "gateway", 60);

    let invite = "/v1/feedback/invite/s1";
    assert!(
        http_call(gw.addr(), "POST", invite, None, "")
            .await
            .contains("401 Unauthorized")
    );
    assert!(
        http_call(gw.addr(), "POST", invite, Some(grant_a.expose()), "")
            .await
            .ends_with("false")
    );

    // A transcript upload must not be able to forge a gateway checkpoint.
    for id in ["s1.checkpoint", "s1%2echeckpoint"] {
        let forged = http_call(
            gw.addr(),
            "PUT",
            &format!("/v1/sessions/{id}"),
            Some(grant_a.expose()),
            "{}",
        )
        .await;
        assert!(forged.contains("400 Bad Request"));
    }
    assert!(
        !dir.path()
            .join("tenants/tenant-a/sessions/s1.checkpoint.json")
            .exists()
    );

    let put_a = http_call(
        gw.addr(),
        "PUT",
        "/v1/sessions/s1",
        Some(grant_a.expose()),
        r#"{"secret":"A"}"#,
    )
    .await;
    assert!(put_a.contains("200 OK"), "{put_a}");

    // Tenant A sees its own session; Tenant B gets 404 for the same session ID.
    let get_a = http_call(
        gw.addr(),
        "GET",
        "/v1/sessions/s1",
        Some(grant_a.expose()),
        "",
    )
    .await;
    assert!(
        get_a.contains("200 OK") && get_a.contains(r#"{"secret":"A"}"#),
        "{get_a}"
    );

    let get_b = http_call(
        gw.addr(),
        "GET",
        "/v1/sessions/s1",
        Some(grant_b.expose()),
        "",
    )
    .await;
    assert!(
        get_b.contains("404 Not Found") && !get_b.contains(r#"{"secret":"A"}"#),
        "{get_b}"
    );
}

#[tokio::test]
async fn incompatible_session_upload_is_not_a_failed_inference() -> Result<()> {
    let root = tempfile::tempdir()?;
    let signer = TenantGrantSigner::new(SecretString::new("upload-test"));
    let grant = signer.issue(&TenantId::remote("fixture")?, "anthropic", 60);
    let gateway = ServerlessGateway::start_with_handlers(
        "127.0.0.1:0".parse()?,
        root.path().to_owned(),
        "unused".into(),
        signer,
        GatewayHandlers {
            turn_executor: Some(Arc::new(|_, _, _| panic!("unexpected turn dispatch"))),
            ..Default::default()
        },
    )
    .await?;
    let addr = gateway.addr();
    let token = Some(grant.expose());
    let body = r#"{"prompt":"hello","provider":"anthropic"}"#;
    let file = "/v1/sessions/probe";
    let turn = "/v1/sessions/probe/turn";
    let blob = r#"{"note":"opaque data"}"#;
    assert!(
        http_call(addr, "PUT", file, token, blob)
            .await
            .starts_with("HTTP/1.1 200")
    );
    for (path, request, message) in [
        (turn, "{}", "invalid turn json"),
        ("/v1/sessions/probe/scoped-turn", body, "missing tool scope"),
    ] {
        let response = http_call(addr, "POST", path, token, request).await;
        assert!(response.starts_with("HTTP/1.1 400"), "{response}");
        assert!(response.ends_with(message));
    }
    assert!(turn_log::read(root.path(), "fixture", "probe").is_empty());
    let response = http_call(addr, "POST", turn, token, body).await;
    assert!(response.starts_with("HTTP/1.1 409"), "{response}");
    assert!(response.contains("new session"));
    assert!(!response.contains("opaque data") && !response.contains("missing field"));
    assert!(
        http_call(addr, "GET", file, token, "")
            .await
            .ends_with(blob)
    );
    assert!(
        !root
            .path()
            .join("tenants/fixture/sessions/probe.checkpoint.json")
            .exists()
    );

    // A fresh native request reads the file before accepting the SSE stream.
    let native = "/v1/sessions/session_upload";
    assert!(
        http_call(addr, "PUT", native, token, "{}")
            .await
            .starts_with("HTTP/1.1 200")
    );
    let response = http_call_with_headers(
        addr,
        "POST",
        &format!("{native}/turn"),
        token,
        body,
        &format!(
            "{STREAM_TURN_HEADER}: 1\r\n{TURN_ID_HEADER}: {}\r\n",
            uuid::Uuid::new_v4()
        ),
    )
    .await;
    assert!(
        response.starts_with("HTTP/1.1 409") && response.contains("new session"),
        "{response}"
    );
    assert!(turn_log::read(root.path(), "fixture", "session_upload").is_empty());
    Ok(())
}

#[tokio::test]
async fn chat_keys_never_reach_checkpoints_or_turn_dispatch() {
    use serde_json::json;

    let root = tempfile::tempdir().unwrap();
    let signer = TenantGrantSigner::new(SecretString::new("guard-test-signer"));
    let grant = signer.issue(&TenantId::remote("guard").unwrap(), "openai", 60);
    let gateway = ServerlessGateway::start(
        "127.0.0.1:0".parse().unwrap(),
        root.path().to_owned(),
        "http://127.0.0.1:0".into(),
        signer,
    )
    .await
    .unwrap();
    let key = "hf_0123456789abcdefghijklmnopqrstuvwxyz";
    let turn = "/v1/sessions/start/turn";
    for (path, body) in [
        (turn, json!({"provider":"openai", "prompt":key})),
        (
            turn,
            json!({"provider":"openai", "prompt":"", "context":{
                "current_message":{"role":"user", "content":[{"type":"text", "text":key}]}
            }}),
        ),
        (
            "/v1/sessions/start/turns/first/interleave",
            json!({"content":key}),
        ),
    ] {
        let reply = http_call(
            gateway.addr(),
            "POST",
            path,
            Some(grant.expose()),
            &body.to_string(),
        )
        .await;
        assert!(
            reply.contains("400 Bad Request") && reply.contains("/login key"),
            "{reply}"
        );
        assert!(!reply.contains(key));
    }
    let store = root.path().join("tenants/guard");
    assert!(!store.join("sessions/start.checkpoint.json").exists());
    assert!(!store.join("onboarding.json").exists());
    assert!(super::turn_log::read(root.path(), "guard", "start").is_empty());
    let status = http_call(gateway.addr(), "GET", "/v1/admin/status", None, "").await;
    assert!(status.contains(r#""total_turns":0"#));
}

#[test]
fn chat_keys_in_legacy_failed_history_do_not_block_the_next_message() {
    use serde_json::json;
    let key = "hf_0123456789abcdefghijklmnopqrstuvwxyz";
    let mut request: TurnRequest = serde_json::from_value(json!({
        "prompt": "hello", "context": {"history":[
            {"role":"user", "content":[{"type":"text", "text":key}]},
            {"role":"assistant", "content":[{"type":"text", "text":"code sample"}]},
            {"role":"user", "content":[{"type":"tool_result", "text":key}]}
        ]}
    }))
    .unwrap();
    request.guard_chat_keys().unwrap();
    let history = &request.context.as_ref().unwrap().history;
    assert_eq!(history[0]["content"][0]["text"], "[redacted key]");
    assert_eq!(history[1]["content"][0]["text"], "code sample");
    assert_eq!(history[2]["content"][0]["text"], key);
    assert_eq!(request.prompt, "hello");
}

#[tokio::test]
async fn gateway_executes_live_turns_through_auth_proxy_with_zero_cross_tenant_leakage() {
    use crate::auth_proxy::{AuthProxyServer, TenantSecretVault};

    // 1. Mock upstream LLM server returning the Authorization header + prompt it saw.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = listener.local_addr().unwrap();
    let _upstream = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut reader = BufReader::new(&mut sock);
                let mut auth = String::new();
                let mut cl = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.unwrap_or(0) == 0
                        || line == "\r\n"
                        || line == "\n"
                    {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("authorization") {
                            auth = v.trim().to_string();
                        } else if k.trim().eq_ignore_ascii_case("content-length") {
                            cl = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let mut body = vec![0u8; cl];
                if cl > 0 {
                    let _ = reader.read_exact(&mut body).await;
                }
                drop(reader);
                let reply = format!(
                    "upstream_auth={auth}|body={}",
                    String::from_utf8_lossy(&body)
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.flush().await;
            });
        }
    });

    // 2. AuthProxy holds tenant secrets; ServerlessGateway holds ZERO secrets.
    let signer = TenantGrantSigner::new(SecretString::new("e2e-signing-key"));
    let vault = TenantSecretVault::new();
    let tenant_a = TenantId::remote("tenant-a").unwrap();
    let tenant_b = TenantId::remote("tenant-b").unwrap();
    vault.insert(&tenant_a, "anthropic", SecretString::new("LIVE_KEY_A"));
    vault.insert(&tenant_b, "anthropic", SecretString::new("LIVE_KEY_B"));

    let proxy = AuthProxyServer::start(
        "127.0.0.1:0".parse().unwrap(),
        upstream_addr,
        signer.clone(),
        vault,
    )
    .await
    .unwrap();

    let dir = tempfile::tempdir().unwrap();
    let gw = ServerlessGateway::start(
        "127.0.0.1:0".parse().unwrap(),
        dir.path().to_path_buf(),
        format!("http://{}", proxy.addr()),
        signer.clone(),
    )
    .await
    .unwrap();

    let grant_a = signer.issue(&tenant_a, "anthropic", 60);
    let grant_b = signer.issue(&tenant_b, "anthropic", 60);

    // 3. Fire concurrent live turns for Tenant A and Tenant B on the same session ID.
    let (turn_a, turn_b) = tokio::join!(
        http_call(
            gw.addr(),
            "POST",
            "/v1/sessions/s1/turn",
            Some(grant_a.expose()),
            r#"{"prompt":"hello from A","provider":"anthropic"}"#,
        ),
        http_call(
            gw.addr(),
            "POST",
            "/v1/sessions/s1/turn",
            Some(grant_b.expose()),
            r#"{"prompt":"hello from B","provider":"anthropic"}"#,
        ),
    );

    assert!(
        turn_a.contains("200 OK") && turn_a.contains("Bearer LIVE_KEY_A"),
        "{turn_a}"
    );
    assert!(
        !turn_a.contains("LIVE_KEY_B") && !turn_a.contains("hello from B"),
        "{turn_a}"
    );

    assert!(
        turn_b.contains("200 OK") && turn_b.contains("Bearer LIVE_KEY_B"),
        "{turn_b}"
    );
    assert!(
        !turn_b.contains("LIVE_KEY_A") && !turn_b.contains("hello from A"),
        "{turn_b}"
    );

    // 4. Verify persisted transcripts in TenantStore are strictly isolated.
    let public = http_call(gw.addr(), "GET", "/v1/admin/status", None, "").await;
    assert!(public.contains("200 OK") && public.contains("session_usage"));
    assert!(!public.contains("last_prompt") && !public.contains("hello from"));
    let saved_a = http_call(
        gw.addr(),
        "GET",
        "/v1/sessions/s1",
        Some(grant_a.expose()),
        "",
    )
    .await;
    assert!(
        saved_a.contains("hello from A") && !saved_a.contains("hello from B"),
        "{saved_a}"
    );

    let saved_b = http_call(
        gw.addr(),
        "GET",
        "/v1/sessions/s1",
        Some(grant_b.expose()),
        "",
    )
    .await;
    assert!(
        saved_b.contains("hello from B") && !saved_b.contains("hello from A"),
        "{saved_b}"
    );
}

#[tokio::test]
async fn gateway_enforces_admin_token_body_limit_and_rate_limit() {
    let dir = tempfile::tempdir().unwrap();
    let signer = TenantGrantSigner::new(SecretString::new("sec-test-key"));
    let exec: TurnExecutor = Arc::new(|_ctx, _sid, _req| {
        Box::pin(async {
            Ok(TurnResult {
                usage: Some(TurnUsage {
                    response_usage: None,
                    execution_env: Some("private-station".into()),
                    execution_env_local: Some(false),
                    model: "measured-model".into(),
                    tokens: Some(25),
                    input_tokens: Some(23),
                    output_tokens: Some(2),
                    api_cost_usd: Some(0.125),
                }),
                served_account: None,
                context: None,
                response: "ok".to_string(),
            })
        })
    });
    let gw = ServerlessGateway::start_with_handlers(
        "127.0.0.1:0".parse().unwrap(),
        dir.path().to_path_buf(),
        "http://127.0.0.1:8787".to_string(),
        signer.clone(),
        GatewayHandlers {
            mobile_models: None,
            mobile_oauth: None,
            turn_admission: None,
            turn_executor: Some(exec),
            worker_attach: None,
            mobile_device: None,
            account_verifier: None,
            reload_handler: None,
            admin_token: Some(SecretString::new("super-secret-admin")),
            max_turns_per_minute: Some(2),
        },
    )
    .await
    .unwrap();

    // 1. /v1/admin/status rejects missing or wrong token, accepts valid token.
    let no_tok = http_call(gw.addr(), "GET", "/v1/admin/status", None, "").await;
    assert!(no_tok.contains("401 Unauthorized"), "{no_tok}");

    let mut sock = TcpStream::connect(gw.addr()).await.unwrap();
    let bad_req = format!(
        "GET /v1/admin/status HTTP/1.1\r\nHost: localhost\r\n{ADMIN_TOKEN_HEADER}: wrong\r\nConnection: close\r\n\r\n"
    );
    sock.write_all(bad_req.as_bytes()).await.unwrap();
    let mut bad_resp = String::new();
    sock.read_to_string(&mut bad_resp).await.unwrap();
    assert!(bad_resp.contains("403 Forbidden"), "{bad_resp}");

    let mut sock = TcpStream::connect(gw.addr()).await.unwrap();
    let ok_req = format!(
        "GET /v1/admin/status HTTP/1.1\r\nHost: localhost\r\n{ADMIN_TOKEN_HEADER}: super-secret-admin\r\nConnection: close\r\n\r\n"
    );
    sock.write_all(ok_req.as_bytes()).await.unwrap();
    let mut ok_resp = String::new();
    sock.read_to_string(&mut ok_resp).await.unwrap();
    assert!(
        ok_resp.contains("200 OK") && ok_resp.contains(r#""ok":true"#),
        "{ok_resp}"
    );

    // 2. Oversized Content-Length rejected with 413 before allocation.
    let mut sock = TcpStream::connect(gw.addr()).await.unwrap();
    let big_req = format!(
        "POST /v1/sessions/s1/turn HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        MAX_BODY_BYTES + 1
    );
    sock.write_all(big_req.as_bytes()).await.unwrap();
    let mut big_resp = String::new();
    sock.read_to_string(&mut big_resp).await.unwrap();
    assert!(big_resp.contains("413 Payload Too Large"), "{big_resp}");

    // 3. Per-tenant rate limit (2/min) blocks 3rd turn with 429.
    let grant = signer.issue(&TenantId::remote("rate-tenant").unwrap(), "anthropic", 60);
    let r1 = http_call(
        gw.addr(),
        "POST",
        "/v1/sessions/s1/turn",
        Some(grant.expose()),
        r#"{"prompt":"1"}"#,
    )
    .await;
    let r2 = http_call_with_client_headers(
        gw.addr(),
        "POST",
        "/v1/sessions/s1/turn",
        Some(grant.expose()),
        r#"{"prompt":"2","plan_title":"A plan","runtime_version":"impersonated"}"#,
        Some("v1.2.3-dev+abc"),
        Some("WiNdOwS"),
    )
    .await;
    let r3 = http_call(
        gw.addr(),
        "POST",
        "/v1/sessions/s1/turn",
        Some(grant.expose()),
        r#"{"prompt":"3"}"#,
    )
    .await;
    assert!(r1.contains("200 OK"), "{r1}");
    assert!(!r1.contains("private-station"));
    assert!(!r1.contains("execution_env_local"));
    assert!(r2.contains("200 OK"), "{r2}");
    assert!(r3.contains("429 Too Many Requests"), "{r3}");

    let mut sock = TcpStream::connect(gw.addr()).await.unwrap();
    sock.write_all(ok_req.as_bytes()).await.unwrap();
    let mut response = String::new();
    sock.read_to_string(&mut response).await.unwrap();
    let (_, body) = response.split_once("\r\n\r\n").unwrap();
    let status: GatewayStatusSnapshot = serde_json::from_str(body).unwrap();
    assert_eq!(status.version, metrics::deployment_revision());
    assert_eq!(
        status.runtime_semver.as_deref(),
        Some(jcode_build_meta::semver())
    );
    let last_error = status.session_usage[0].last_error.clone().unwrap();
    assert_eq!(last_error.message, "429: tenant rate limit exceeded");
    assert!(last_error.at_unix_s > 0);
    assert_eq!(
        status.session_usage,
        vec![SessionUsageSnapshot {
            prompt_count: Some(2),
            last_error: Some(last_error),
            execution_env: Some("private-station".into()),
            execution_env_local: Some(false),
            last_prompt: Some("2".into()),
            stable_version_at_use: None,
            runtime_version: Some(jcode_build_meta::semver().to_owned()),
            plan_title: Some("A plan".into()),
            client_os: Some("windows".into()),
            client_version: Some("v1.2.3-dev+abc".into()),
            tenant_id: "rate-tenant".into(),
            session_id: "s1".into(),
            provider: Some("anthropic".into()),
            model: Some("measured-model".into()),
            tokens: Some(50),
            input_tokens: Some(46),
            output_tokens: Some(4),
            api_cost_usd: Some(0.25),
        }]
    );
}

#[tokio::test]
async fn jcode_account_exchange_imports_byok_credentials_into_auth_proxy_and_runs_turn() {
    use crate::auth_proxy::{AuthProxyServer, TenantSecretVault};

    // 1. Mock upstream LLM server echoing the Authorization header it received.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = listener.local_addr().unwrap();
    let _upstream = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut reader = BufReader::new(&mut sock);
                let mut auth = String::new();
                let mut cl = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.unwrap_or(0) == 0
                        || line == "\r\n"
                        || line == "\n"
                    {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("authorization") {
                            auth = v.trim().to_string();
                        } else if k.trim().eq_ignore_ascii_case("content-length") {
                            cl = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let mut body = vec![0u8; cl];
                if cl > 0 {
                    let _ = reader.read_exact(&mut body).await;
                }
                drop(reader);
                let reply = format!("byok_auth={auth}");
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.flush().await;
            });
        }
    });

    let signer = TenantGrantSigner::new(SecretString::new("byok-exchange-key"));
    let vault = TenantSecretVault::new();
    let proxy = AuthProxyServer::start(
        "127.0.0.1:0".parse().unwrap(),
        upstream_addr,
        signer.clone(),
        vault,
    )
    .await
    .unwrap();

    let verifier: AccountVerifier = Arc::new(|tok| {
        Box::pin(async move {
            if tok == "jcode-acct-alice" {
                TenantId::remote("user-alice")
            } else if tok == "local-fixture" {
                Ok(TenantId::Local)
            } else {
                anyhow::bail!("unknown account token")
            }
        })
    });

    let dir = tempfile::tempdir().unwrap();
    let gw = ServerlessGateway::start_with_handlers(
        "127.0.0.1:0".parse().unwrap(),
        dir.path().to_path_buf(),
        format!("http://{}", proxy.addr()),
        signer,
        GatewayHandlers {
            account_verifier: Some(verifier),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // Invalid Jcode account token rejected with 401.
    let bad = http_call(
        gw.addr(),
        "POST",
        "/v1/auth/exchange",
        None,
        r#"{"account_token":"bogus","provider":"anthropic"}"#,
    )
    .await;
    assert!(bad.contains("401 Unauthorized"), "{bad}");

    let local = http_call(gw.addr(), "POST", "/v1/auth/exchange", None,
        r#"{"account_token":"local-fixture","provider":"anthropic","account_email":"test@example.org"}"#).await;
    assert!(local.starts_with("HTTP/1.1 401"));
    assert!(!dir.path().join("account.json").exists());
    assert!(!dir.path().join("tenants/local").exists());

    // Valid Jcode account token exchanges for a grant AND imports Alice's BYOK key into AuthProxy.
    let exch = http_call(
        gw.addr(),
        "POST",
        "/v1/auth/exchange",
        None,
        r#"{"account_token":"jcode-acct-alice","provider":"anthropic","credentials":{"anthropic":"ALICE_BYOK_KEY"}}"#,
    )
    .await;
    assert!(exch.contains("200 OK"), "{exch}");
    let (_, json_body) = exch.split_once("\r\n\r\n").unwrap();
    let parsed: serde_json::Value = serde_json::from_str(json_body).unwrap();
    let grant = parsed["grant"].as_str().unwrap();
    assert_eq!(parsed["imported_providers"], 1);

    // The optional manifest must survive the authenticated gateway-to-proxy
    // exchange, not merely deserialize successfully at either end.
    let policy_exchange = http_call(
        gw.addr(),
        "POST",
        "/v1/auth/exchange",
        None,
        &serde_json::json!({
            "account_token":"jcode-acct-alice","provider":"anthropic",
            "credentials":{"anthropic":"ALICE_BYOK_KEY"},
            "routing":{"version":1,"failover_enabled":false,"routes":[{
                "slot":"anthropic","account_key":"anthropic-api","provider":"anthropic",
                "priority":2,"auto_switch":false
            }]}
        })
        .to_string(),
    )
    .await;
    assert!(policy_exchange.contains("200 OK"), "{policy_exchange}");
    let policy = http_call(proxy.addr(), "GET", "/v1/vault/routing", Some(grant), "").await;
    assert!(policy.contains("200 OK"), "{policy}");
    assert!(!policy.contains("ALICE_BYOK_KEY"));
    let policy: serde_json::Value =
        serde_json::from_str(policy.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(
        policy["routing"]["routes"][0]["account_key"],
        "anthropic-api"
    );
    assert_eq!(policy["routing"]["routes"][0]["auto_switch"], false);
    assert_eq!(policy["routing"]["failover_enabled"], false);

    let empty = http_call(
        gw.addr(), "POST", "/v1/auth/exchange", None,
        r#"{"account_token":"jcode-acct-alice","provider":"anthropic","credentials":{},"routing":{"version":1,"failover_enabled":true,"routes":[]}}"#,
    ).await;
    assert!(empty.starts_with("HTTP/1.1 400 Bad Request"));
    let renewal = http_call(
        gw.addr(),
        "POST",
        "/v1/auth/exchange",
        None,
        r#"{"account_token":"jcode-acct-alice","provider":"anthropic","credentials":{}}"#,
    )
    .await;
    assert!(renewal.starts_with("HTTP/1.1 200 OK"));
    let unchanged = http_call(proxy.addr(), "GET", "/v1/vault/routing", Some(grant), "").await;
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(unchanged.split_once("\r\n\r\n").unwrap().1)
            .unwrap(),
        policy
    );

    // Legacy clients defaulted to Anthropic even with only Gemini slots.
    // Reject during bootstrap without replacing Alice's working vault.
    let unsupported = http_call(
        gw.addr(),
        "POST",
        "/v1/auth/exchange",
        None,
        r#"{"account_token":"jcode-acct-alice","provider":"anthropic","credentials":{"gemini":"secret-a","gemini#2":"secret-b"}}"#,
    )
    .await;
    assert!(unsupported.contains("400 Bad Request"), "{unsupported}");
    assert!(unsupported.contains("--no-serverless"));
    assert!(!unsupported.contains("secret-"));

    // Alice immediately executes a turn using her imported BYOK credential!
    let turn = http_call(
        gw.addr(),
        "POST",
        "/v1/sessions/s-byok/turn",
        Some(grant),
        r#"{"prompt":"hi","provider":"anthropic"}"#,
    )
    .await;
    assert!(
        turn.contains("200 OK") && turn.contains("Bearer ALICE_BYOK_KEY"),
        "{turn}"
    );
}

#[tokio::test]
async fn gateway_recovers_inflight_checkpoints_on_boot_and_handles_event_driven_reload() {
    let dir = tempfile::tempdir().unwrap();
    let signer = TenantGrantSigner::new(SecretString::new("reload-test-key"));
    let tenant = TenantId::remote("alice-resume").unwrap();

    // 1. Seed an interrupted in-flight checkpoint left by a previous binary before reload.
    let grant = signer.issue(&tenant, "anthropic", 60);
    let ctx = TenantContext::remote(
        tenant.clone(),
        dir.path(),
        "http://127.0.0.1:8787".to_string(),
        grant.clone(),
    )
    .unwrap();
    let cp = TurnCheckpoint {
        grant_provider: Some("anthropic".into()),
        context: None,
        tenant_id: tenant.as_key().to_string(),
        session_id: "s-interrupted".to_string(),
        prompt: "finish refactor".to_string(),
        provider: "anthropic".to_string(),
        in_flight: true,
        turn_clock: None,
        pending_turn_id: Some("original-turn".into()),
        pending_dispatch: Some(uuid::Uuid::new_v4().to_string()),
        continuity: None,
        updated_at_unix_s: now_unix_s(),
        recent_attempt_ids: vec![],
    };
    ctx.store()
        .write_scoped(
            "sessions/s-interrupted.checkpoint.json",
            &serde_json::to_vec(&cp).unwrap(),
        )
        .unwrap();

    // This older entry sorts first. A request provider alone must not
    // bootstrap credentials, consume the queue identity, or hide its prompt.
    let legacy_path = "sessions/a-unproven.checkpoint.json";
    let legacy = serde_json::to_vec(&TurnCheckpoint {
        session_id: "a-unproven".into(),
        grant_provider: None,
        ..cp.clone()
    })
    .unwrap();
    ctx.store().write_scoped(legacy_path, &legacy).unwrap();

    // 2. Boot the new gateway generation; it should detect & resume the checkpoint automatically.
    let exec: TurnExecutor = Arc::new(|_ctx, sid, req| {
        Box::pin(async move {
            Ok(TurnResult {
                usage: None,
                served_account: None,
                context: None,
                response: format!("resumed:{sid}:{}", req.prompt),
            })
        })
    });
    let reload: ReloadHandler = Arc::new(|req| {
        Box::pin(async move {
            Ok(format!(
                "triggered reload for {}",
                req.release_tag.unwrap_or_else(|| "latest".to_string())
            ))
        })
    });
    let gw = ServerlessGateway::start_with_handlers(
        "127.0.0.1:0".parse().unwrap(),
        dir.path().to_path_buf(),
        "http://127.0.0.1:8787".to_string(),
        signer,
        GatewayHandlers {
            turn_executor: Some(exec),
            reload_handler: Some(reload),
            admin_token: Some(SecretString::new("release-hook-secret")),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // Wait briefly for the background boot-resume task to finish.
    for _ in 0..40 {
        if let Ok(raw) = ctx.store().read_scoped("sessions/s-interrupted.json")
            && String::from_utf8_lossy(&raw).contains("resumed:s-interrupted:finish refactor")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let saved = String::from_utf8(
        ctx.store()
            .read_scoped("sessions/s-interrupted.json")
            .unwrap(),
    )
    .unwrap();
    assert!(
        saved.contains("resumed:s-interrupted:finish refactor"),
        "{saved}"
    );

    // Checkpoint should now be cleared (in_flight == false).
    let cleared: TurnCheckpoint = serde_json::from_slice(
        &ctx.store()
            .read_scoped("sessions/s-interrupted.checkpoint.json")
            .unwrap(),
    )
    .unwrap();
    assert!(!cleared.in_flight);
    assert!(cleared.grant_provider.is_none());
    assert_eq!(ctx.store().read_scoped(legacy_path).unwrap(), legacy);
    let held: TurnCheckpoint = serde_json::from_slice(&legacy).unwrap();
    assert_eq!(held.prompt, cp.prompt);
    assert!(held.in_flight && !held.can_dispatch());
    assert!(
        ctx.store()
            .read_optional("sessions/a-unproven.json")
            .unwrap()
            .is_none()
    );

    // 3. Event-driven POST /v1/admin/reload rejects unauth (401) and accepts valid admin token (202).
    let unauth = http_call(
        gw.addr(),
        "POST",
        "/v1/admin/reload",
        None,
        r#"{"release_tag":"v1.2.0"}"#,
    )
    .await;
    assert!(unauth.contains("401 Unauthorized"), "{unauth}");

    let mut sock = TcpStream::connect(gw.addr()).await.unwrap();
    let body = r#"{"release_tag":"v1.2.0"}"#;
    let req = format!(
        "POST /v1/admin/reload HTTP/1.1\r\nHost: localhost\r\n{ADMIN_TOKEN_HEADER}: release-hook-secret\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    sock.write_all(req.as_bytes()).await.unwrap();
    let mut resp = String::new();
    sock.read_to_string(&mut resp).await.unwrap();
    assert!(
        resp.contains("202 Accepted") && resp.contains("triggered reload for v1.2.0"),
        "{resp}"
    );
}

#[test]
fn admin_session_path_rejects_traversal() {
    let root = std::path::Path::new("/srv");
    assert_eq!(
        super::admin_session_path(root, "t-1/session_a_1").unwrap(),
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
        assert!(super::admin_session_path(root, bad).is_none(), "{bad}");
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

#[test]
fn body_read_timeout_scales_with_declared_size() {
    assert_eq!(body_read_timeout(0), REQUEST_READ_TIMEOUT);
    // A 4 MiB conversation body on a slow phone uplink gets over a minute.
    assert!(body_read_timeout(4 * 1024 * 1024) >= Duration::from_secs(75));
    assert!(body_read_timeout(MAX_BODY_BYTES) <= Duration::from_secs(600));
}
