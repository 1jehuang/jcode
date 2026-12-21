use super::*;

/// Mock provider that on turn 1 invokes `write` to create `marker.txt`,
/// and on turn 2 echoes the tool result back as the assistant's reply.
#[derive(Default)]
struct WriteToolProvider {
    calls: AtomicUsize,
    first_tool: Option<Arc<tokio::sync::Barrier>>,
}

#[async_trait]
impl Provider for WriteToolProvider {
    async fn complete(
        &self,
        messages: &[Message],
        _tools: &[ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<EventStream> {
        let step = self.calls.fetch_add(1, Ordering::SeqCst);
        let events: Vec<Result<StreamEvent>> = if step == 0 {
            if let Some(gate) = &self.first_tool {
                gate.wait().await; // The turn has been admitted.
                gate.wait().await; // The old gateway is draining.
            }
            vec![
                Ok(StreamEvent::ToolUseStart {
                    id: "call_write_1".to_string(),
                    name: "write".to_string(),
                }),
                Ok(StreamEvent::ToolInputDelta(
                    serde_json::json!({
                        "file_path": "marker.txt",
                        "content": "hello from reverse worker"
                    })
                    .to_string(),
                )),
                Ok(StreamEvent::ToolUseEnd),
                Ok(StreamEvent::MessageEnd {
                    stop_reason: Some("tool_use".to_string()),
                }),
            ]
        } else {
            let lost = messages.iter().flat_map(|m| &m.content).any(|block| {
                matches!(block, crate::message::ContentBlock::ToolResult {
                    tool_use_id, content, is_error: Some(true)
                } if tool_use_id == "call_write_1" && content.contains("outcome unknown")
                    && content.contains("Verify the effects"))
            });
            let last_text = if lost {
                "Checking the write instead of repeating it".to_string()
            } else {
                format!("done after {} messages", messages.len())
            };
            vec![
                Ok(StreamEvent::TextDelta(last_text)),
                Ok(StreamEvent::MessageEnd {
                    stop_reason: Some("end_turn".to_string()),
                }),
            ]
        };
        Ok(Box::pin(stream::iter(events)))
    }

    fn name(&self) -> &str {
        "mock-serverless"
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self {
            calls: AtomicUsize::new(self.calls.load(Ordering::SeqCst)),
            first_tool: self.first_tool.clone(),
        })
    }
}

#[tokio::test]
#[allow(clippy::await_holding_lock)] // serializes the env overlay this test writes
async fn gateway_turn_routes_agent_tools_over_reverse_connected_worker() {
    let storage_dir = tempfile::tempdir().unwrap();
    let local_workspace = tempfile::tempdir().unwrap();
    let signer = TenantGrantSigner::new(SecretString::new("reverse-worker-e2e-key"));
    let tenant = TenantId::remote("tenant-local").unwrap();
    let grant = signer.issue(&tenant, "anthropic", 60);

    let provider_factory: ProviderFactory =
        Arc::new(|_ctx, _provider| Ok(Arc::new(WriteToolProvider::default())));

    let gw = start_agent_gateway(
        "127.0.0.1:0".parse().unwrap(),
        storage_dir.path().to_path_buf(),
        "http://127.0.0.1:8787".to_string(),
        signer,
        provider_factory,
    )
    .await
    .unwrap();

    // 1. Local machine connects outbound to the remote gateway as the exec-worker.
    let gw_addr = gw.addr().to_string();
    let grant_str = grant.expose().to_string();
    let ws_path = local_workspace.path().to_path_buf();
    let client_env = uuid::Uuid::new_v4();
    // `worker_env_name()` falls back to `/etc/hostname` and `HOSTNAME`, which
    // exist on the Linux CI hosts but not on every dev OS (macOS has neither
    // in a test process). The usage record pairs `execution_env_local` with
    // the worker's announced name, so pin one through the env overlay.
    let _env_guard = crate::storage::lock_test_env();
    let prev_env_name = jcode_env::var_os(remote_exec::ENV_NAME_ENV);
    crate::env::set_var(remote_exec::ENV_NAME_ENV, "test-reverse-host");
    let worker_task = tokio::spawn(async move {
        let _ = remote_exec::connect_worker_to_gateway_ready(
            &gw_addr,
            "s-reverse",
            &grant_str,
            Some(&ws_path),
            client_env,
            None,
        )
        .await;
    });

    // Wait briefly for the reverse worker handshake to attach. `has_remote_worker`
    // only reserves the tenant-scoped namespace (it is true before any worker
    // binds), so poll the live environment list instead.
    let scoped = scoped_session_id(&tenant, "s-reverse");
    for _ in 0..500 {
        if remote_exec::list_envs(&scoped).iter().any(|e| e.online) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(
        remote_exec::list_envs(&scoped).iter().any(|e| e.online),
        "reverse worker did not attach"
    );

    // 2. Send a live turn to /v1/sessions/s-reverse/turn.
    let body = serde_json::json!({
        "prompt": "create marker.txt", "provider": "anthropic",
        "context": { "submitting_client_env": client_env.to_string() }
    })
    .to_string();
    let mut sock = TcpStream::connect(gw.addr()).await.unwrap();
    let req = format!(
        "POST /v1/sessions/s-reverse/turn HTTP/1.1\r\nHost: localhost\r\n{}: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        jcode_serverless::auth_proxy::GRANT_HEADER,
        grant.expose(),
        body.len()
    );
    sock.write_all(req.as_bytes()).await.unwrap();
    sock.flush().await.unwrap();
    let mut resp = String::new();
    sock.read_to_string(&mut resp).await.unwrap();

    assert!(
        resp.contains("200 OK"),
        "unexpected gateway response: {resp}"
    );
    assert!(
        resp.contains("done after"),
        "expected agent reply in response: {resp}"
    );

    // 3. Verify the tool actually ran on the local machine's workspace!
    let written = std::fs::read_to_string(local_workspace.path().join("marker.txt")).unwrap();
    assert_eq!(written, "hello from reverse worker");

    // The worker handshake and submitting turn agree. The gateway records the
    // selected worker as local without exposing the tag in the tenant reply.
    assert!(!resp.contains("execution_env_local"));
    let record = std::fs::read_dir(storage_dir.path().join("gateway-session-usage"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap();
    assert_eq!(record["row"]["execution_env_local"], true);

    match prev_env_name {
        Some(value) => crate::env::set_var(remote_exec::ENV_NAME_ENV, value),
        None => crate::env::remove_var(remote_exec::ENV_NAME_ENV),
    }
    remote_exec::unregister_session_worker(&scoped).await;
    worker_task.abort();
}

#[tokio::test]
async fn foreground_worker_eof_after_dispatch_returns_uncertainty_to_the_agent() -> Result<()> {
    use tokio::io::{AsyncBufReadExt, BufReader, duplex, split};
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let storage = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let tenant = TenantId::remote("foreground-test")?;
    let signer = TenantGrantSigner::new(SecretString::new("foreground-test-key"));
    let grant = signer.issue(&tenant, "anthropic", 60);
    let provider = Arc::new(WriteToolProvider::default());
    let model = provider.clone();
    let gateway = start_agent_gateway(
        "127.0.0.1:0".parse()?,
        storage.path().into(),
        "http://127.0.0.1:1".into(),
        signer,
        Arc::new(move |_, _| Ok(model.clone())),
    )
    .await?;
    let scoped = scoped_session_id(&tenant, "foreground");
    let (local, peer) = duplex(8192);
    let (reader, writer) = split(local);
    remote_exec::attach_session_worker_stream(
        &scoped,
        reader,
        writer,
        Some(workspace.path().into()),
    )
    .await;
    let marker = workspace.path().join("marker.txt");
    let run = async {
        let client = reqwest::Client::builder().no_proxy().build()?;
        let post = client
            .post(format!(
                "http://{}/v1/sessions/foreground/turn",
                gateway.addr()
            ))
            .header(jcode_serverless::auth_proxy::GRANT_HEADER, grant.expose())
            .json(&serde_json::json!({"prompt":"write once", "provider":"anthropic"}))
            .send();
        let worker = async {
            let mut line = String::new();
            let mut socket = BufReader::new(peer);
            socket.read_line(&mut line).await?;
            let frame: serde_json::Value = serde_json::from_str(&line)?;
            assert_eq!(frame["name"], "write");
            // Simulate the worker exiting after a successful side effect but
            // before sending its receipt. The gateway cannot know it succeeded.
            std::fs::write(&marker, frame["input"]["content"].as_str().unwrap())?;
            drop(socket);
            Ok::<_, anyhow::Error>(())
        };
        let (response, dispatched) = tokio::join!(post, worker);
        dispatched?;
        let response: serde_json::Value = response?.error_for_status()?.json().await?;
        assert_eq!(
            response["response"],
            "Checking the write instead of repeating it"
        );
        assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            std::fs::read_to_string(&marker)?,
            "hello from reverse worker"
        );
        Ok::<_, anyhow::Error>(())
    };
    let result = tokio::time::timeout(std::time::Duration::from_secs(10), run).await;
    remote_exec::unregister_session_worker(&scoped).await;
    result?
}

#[tokio::test]
async fn multi_tenant_concurrent_reverse_workers_and_turns_are_strictly_isolated() {
    let storage_dir = tempfile::tempdir().unwrap();
    let ws_a = tempfile::tempdir().unwrap();
    let ws_b = tempfile::tempdir().unwrap();
    let signer = TenantGrantSigner::new(SecretString::new("multi-tenant-e2e-key"));
    let tenant_a = TenantId::remote("tenant-alpha").unwrap();
    let tenant_b = TenantId::remote("tenant-beta").unwrap();
    let grant_a = signer.issue(&tenant_a, "anthropic", 60);
    let grant_b = signer.issue(&tenant_b, "anthropic", 60);

    struct TenantTaggedWriteProvider {
        tenant: String,
        calls: AtomicUsize,
    }

    #[async_trait]
    impl Provider for TenantTaggedWriteProvider {
        async fn complete(
            &self,
            _messages: &[Message],
            _tools: &[ToolDefinition],
            _system: &str,
            _resume_session_id: Option<&str>,
        ) -> Result<EventStream> {
            let step = self.calls.fetch_add(1, Ordering::SeqCst);
            let events: Vec<Result<StreamEvent>> = if step == 0 {
                vec![
                    Ok(StreamEvent::ToolUseStart {
                        id: format!("call_{}", self.tenant),
                        name: "write".to_string(),
                    }),
                    Ok(StreamEvent::ToolInputDelta(
                        serde_json::json!({
                            "file_path": "tenant.txt",
                            "content": format!("owned-by-{}", self.tenant)
                        })
                        .to_string(),
                    )),
                    Ok(StreamEvent::ToolUseEnd),
                    Ok(StreamEvent::MessageEnd {
                        stop_reason: Some("tool_use".to_string()),
                    }),
                ]
            } else {
                vec![
                    Ok(StreamEvent::TextDelta(format!("ok-{}", self.tenant))),
                    Ok(StreamEvent::MessageEnd {
                        stop_reason: Some("end_turn".to_string()),
                    }),
                ]
            };
            Ok(Box::pin(stream::iter(events)))
        }

        fn name(&self) -> &str {
            "mock-multi-tenant"
        }

        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(Self {
                tenant: self.tenant.clone(),
                calls: AtomicUsize::new(self.calls.load(Ordering::SeqCst)),
            })
        }
    }

    let provider_factory: ProviderFactory = Arc::new(|ctx, _provider| {
        Ok(Arc::new(TenantTaggedWriteProvider {
            tenant: ctx.tenant_id().as_key().to_string(),
            calls: AtomicUsize::new(0),
        }))
    });

    let gw = start_agent_gateway(
        "127.0.0.1:0".parse().unwrap(),
        storage_dir.path().to_path_buf(),
        "http://127.0.0.1:8787".to_string(),
        signer,
        provider_factory,
    )
    .await
    .unwrap();

    // Both tenants attach reverse workers using the SAME session ID `s-shared`.
    let gw_addr = gw.addr().to_string();
    let ga = grant_a.expose().to_string();
    let gb = grant_b.expose().to_string();
    let pa = ws_a.path().to_path_buf();
    let pb = ws_b.path().to_path_buf();
    let wa = tokio::spawn({
        let gw_addr = gw_addr.clone();
        async move {
            let _ =
                remote_exec::connect_worker_to_gateway(&gw_addr, "s-shared", &ga, Some(&pa)).await;
        }
    });
    let wb = tokio::spawn(async move {
        let _ = remote_exec::connect_worker_to_gateway(&gw_addr, "s-shared", &gb, Some(&pb)).await;
    });

    let scoped_a = scoped_session_id(&tenant_a, "s-shared");
    let scoped_b = scoped_session_id(&tenant_b, "s-shared");
    // `has_remote_worker` reserves the tenant-scoped namespace before any
    // worker binds, so wait for both live environments instead.
    for _ in 0..500 {
        if remote_exec::list_envs(&scoped_a).iter().any(|e| e.online)
            && remote_exec::list_envs(&scoped_b).iter().any(|e| e.online)
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(remote_exec::list_envs(&scoped_a).iter().any(|e| e.online));
    assert!(remote_exec::list_envs(&scoped_b).iter().any(|e| e.online));

    async fn post_turn(addr: SocketAddr, grant: &str, body: &str) -> String {
        let mut sock = TcpStream::connect(addr).await.unwrap();
        let req = format!(
            "POST /v1/sessions/s-shared/turn HTTP/1.1\r\nHost: localhost\r\n{}: {grant}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            jcode_serverless::auth_proxy::GRANT_HEADER,
            body.len()
        );
        sock.write_all(req.as_bytes()).await.unwrap();
        sock.flush().await.unwrap();
        let mut resp = String::new();
        sock.read_to_string(&mut resp).await.unwrap();
        resp
    }

    let (resp_a, resp_b) = tokio::join!(
        post_turn(
            gw.addr(),
            grant_a.expose(),
            r#"{"prompt":"write A","provider":"anthropic"}"#,
        ),
        post_turn(
            gw.addr(),
            grant_b.expose(),
            r#"{"prompt":"write B","provider":"anthropic"}"#,
        ),
    );

    assert!(
        resp_a.contains("200 OK") && resp_a.contains("ok-tenant-alpha"),
        "{resp_a}"
    );
    assert!(!resp_a.contains("tenant-beta"), "{resp_a}");
    assert!(
        resp_b.contains("200 OK") && resp_b.contains("ok-tenant-beta"),
        "{resp_b}"
    );
    assert!(!resp_b.contains("tenant-alpha"), "{resp_b}");

    assert_eq!(
        std::fs::read_to_string(ws_a.path().join("tenant.txt")).unwrap(),
        "owned-by-tenant-alpha"
    );
    assert_eq!(
        std::fs::read_to_string(ws_b.path().join("tenant.txt")).unwrap(),
        "owned-by-tenant-beta"
    );

    remote_exec::unregister_session_worker(&scoped_a).await;
    remote_exec::unregister_session_worker(&scoped_b).await;
    wa.abort();
    wb.abort();
}

#[tokio::test]
async fn serverless_gateway_never_exposes_selfdev_tools() {
    let provider: Arc<dyn Provider> = Arc::new(WriteToolProvider::default());
    let registry = serverless_registry(provider).await;
    let names = registry.tool_names().await;
    for blocked in SERVERLESS_BLOCKED_TOOLS {
        assert!(
            !names.iter().any(|n| n == blocked),
            "{blocked} must never be registered in serverless runtime: {names:?}"
        );
    }
}

#[tokio::test]
async fn rolling_handoff_continues_after_write_exactly_once() -> Result<()> {
    use jcode_serverless::auth_proxy::GRANT_HEADER;
    use jcode_serverless::gateway::{ADMIN_TOKEN_HEADER, TURN_ID_HEADER};
    use serde_json::{Value, json};
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let root = tempfile::tempdir()?;
    let workspace = tempfile::tempdir()?;
    let tenant = TenantId::remote("rolling-test")?;
    let signer = || TenantGrantSigner::new(SecretString::new("roll-test-key"));
    let grant = signer().issue(&tenant, "anthropic", 600);
    let other = signer().issue(&TenantId::remote("other-tenant")?, "anthropic", 60);
    let gate = Arc::new(tokio::sync::Barrier::new(2));
    let provider = Arc::new(WriteToolProvider {
        first_tool: Some(gate.clone()),
        ..Default::default()
    });
    let shared = provider.clone();
    let factory: ProviderFactory = Arc::new(move |_, _| Ok(shared.clone()));
    let start = || {
        start_agent_gateway(
            "127.0.0.1:0".parse().unwrap(),
            root.path().into(),
            "http://127.0.0.1:1".into(),
            signer(),
            factory.clone(),
        )
    };
    let original = jcode_env::var_os("JCODE_ADMIN_TOKEN");
    crate::env::set_var("JCODE_ADMIN_TOKEN", "roll-admin");
    let old = start().await?;
    let new = start().await?;
    if let Some(value) = original {
        crate::env::set_var("JCODE_ADMIN_TOKEN", value)
    } else {
        crate::env::remove_var("JCODE_ADMIN_TOKEN")
    }
    let client = reqwest::Client::builder().no_proxy().build()?;
    let drain = format!("http://{}/v1/admin/drain", old.addr());
    assert_eq!(client.post(&drain).send().await?.status(), 403);
    let env = uuid::Uuid::new_v4();
    let scoped = scoped_session_id(&tenant, "handoff");
    let attach = |addr: std::net::SocketAddr| {
        let path = workspace.path().to_owned();
        let secret = grant.expose().to_owned();
        tokio::spawn(async move {
            remote_exec::connect_worker_to_gateway_ready(
                &addr.to_string(),
                "handoff",
                &secret,
                Some(&path),
                env,
                None,
            )
            .await
        })
    };
    let ready = || async {
        tokio::time::timeout(std::time::Duration::from_secs(4), async {
            while !remote_exec::list_envs(&scoped).iter().any(|e| e.online) {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
    };
    let worker = attach(old.addr());
    ready().await?;
    let body = json!({"prompt":"create the marker once", "provider":"anthropic","context":{"submitting_client_env":env.to_string()}});
    let post = |addr: std::net::SocketAddr, path: &str, auth: &str, turn: &str| {
        client
            .post(format!("http://{addr}/v1/sessions/handoff/{path}"))
            .header(GRANT_HEADER, auth)
            .header(TURN_ID_HEADER, turn)
            .header("x-jcode-handoff", "v1")
            .json(&body)
    };
    let first = post(old.addr(), "turn", grant.expose(), "logical-turn").send();
    let switch = async {
        gate.wait().await;
        client
            .post(&drain)
            .header(ADMIN_TOKEN_HEADER, "roll-admin")
            .send()
            .await?
            .error_for_status()?;
        gate.wait().await;
        Ok::<_, reqwest::Error>(())
    };
    let (first, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::try_join!(first, switch)
    })
    .await??;
    let first: Value = serde_json::from_str(&first.text().await?)?;
    let token = first["handoff"]
        .as_str()
        .unwrap_or_else(|| panic!("missing receipt: {first}"));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    let path = workspace.path().join("marker.txt");
    assert_eq!(std::fs::read_to_string(&path)?, "hello from reverse worker");
    std::fs::write(&path, "must not overwrite")?;
    worker.abort();
    remote_exec::unregister_session_worker(&scoped).await;
    let worker = attach(new.addr());
    ready().await?;
    let resume = |auth: &str, turn: &str| {
        post(new.addr(), "resume", auth, turn).header("x-jcode-resume", token)
    };
    assert_eq!(
        resume(other.expose(), "logical-turn")
            .send()
            .await?
            .status(),
        409
    );
    assert_eq!(
        resume(grant.expose(), "wrong-turn").send().await?.status(),
        409
    );
    // A worker can outlive the old coordinator. Keep the same resume request
    // pending while it owns the journal, without consuming a second receipt.
    let draining = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(root.path().join("tenants/rolling-test/swarms/handoff.lock"))?;
    draining.try_lock()?;
    let mut pending = Box::pin(resume(grant.expose(), "logical-turn").send());
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(200), &mut pending)
            .await
            .is_err()
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    drop(draining);
    let result = tokio::time::timeout(std::time::Duration::from_secs(10), pending).await??;
    let text = result.text().await?;
    assert!(text.contains("done after"), "{text}");
    assert_eq!(
        resume(grant.expose(), "logical-turn")
            .send()
            .await?
            .status(),
        409
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    assert_eq!(std::fs::read_to_string(path)?, "must not overwrite");
    let transcript: Value = serde_json::from_slice(&std::fs::read(
        root.path()
            .join("tenants/rolling-test/sessions/handoff.json"),
    )?)?;
    assert_eq!(transcript["turns"].as_array().unwrap().len(), 1);
    let history = transcript["context"]["history"].to_string();
    assert_eq!(
        history.matches("call_write_1").count(),
        2,
        "one tool use and one result: {history}"
    );
    assert_eq!(history.matches("create the marker once").count(), 1);
    worker.abort();
    remote_exec::unregister_session_worker(&scoped).await;
    Ok(())
}
