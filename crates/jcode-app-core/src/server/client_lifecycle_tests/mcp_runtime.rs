use super::*;
use serde_json::{Value, json};

struct MetadataOnlyProvider;
#[async_trait]
impl Provider for MetadataOnlyProvider {
    async fn complete(
        &self,
        _: &[Message],
        _: &[ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        anyhow::bail!("MCP control must not request inference")
    }
    fn name(&self) -> &str {
        "mcp-runtime-control"
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(Self)
    }
}

async fn receive(reader: &mut BufReader<crate::transport::ReadHalf>) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).await.unwrap() > 0);
        serde_json::from_str(&line).unwrap()
    })
    .await
    .expect("MCP control socket response")
}

#[tokio::test]
async fn mcp_inspection_uses_the_attached_registry_while_its_agent_is_busy() {
    let _env = crate::storage::lock_test_env();
    let home = IsolatedReloadRecoveryEnv::new();
    std::fs::write(
        home._home.path().join("mcp.json"),
        json!({"servers":{"disabled":{"command":"must-not-start","disabled":true}}}).to_string(),
    )
    .unwrap();
    let server = crate::server::Server::new(Arc::new(MetadataOnlyProvider));
    let runtime = crate::server::runtime::ServerRuntime::from_server(&server);
    let socket = home._runtime.path().join("mcp.sock");
    let listener = crate::transport::Listener::bind(&socket).unwrap();
    let accept = runtime.spawn_main_accept_loop(listener);
    let client = crate::transport::Stream::connect(&socket).await.unwrap();
    let (read, mut write) = client.into_split();
    let mut read = BufReader::new(read);
    write
        .write_all(
            format!(
                "{}\n",
                json!({"type":"subscribe","id":1,"working_dir":home._home.path()})
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    loop {
        let event = receive(&mut read).await;
        if event["type"] == "done" && event["id"] == 1 {
            break;
        }
        assert_ne!(event["type"], "error", "{event}");
    }
    let agent = server
        .sessions
        .read()
        .await
        .values()
        .next()
        .unwrap()
        .clone();
    let busy = agent.lock().await;
    write
        .write_all(
            b"{\"type\":\"runtime_command\",\"id\":2,\"command\":\"mcp\",\"args\":[\"inspect\"]}\n",
        )
        .await
        .unwrap();
    loop {
        let event = receive(&mut read).await;
        if event["id"] == 2 && event["type"] != "ack" {
            assert_eq!(event["type"], "runtime_command_result", "{event}");
            assert_eq!(event["command"], "mcp");
            assert_eq!(event["data"]["servers"][0]["name"], "disabled");
            assert_eq!(event["data"]["servers"][0]["status"], "disabled");
            break;
        }
    }
    write
        .write_all(b"{\"type\":\"ping\",\"id\":3}\n")
        .await
        .unwrap();
    loop {
        let event = receive(&mut read).await;
        if event["type"] == "pong" && event["id"] == 3 {
            assert!(
                event["capabilities"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("mcp_management"))
            );
            break;
        }
    }
    drop(busy);
    drop(write);
    drop(read);
    runtime.shutdown().await;
    accept.await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn live_attachment_preserves_a_disconnected_mcp_server() {
    let _env = crate::storage::lock_test_env();
    let home = IsolatedReloadRecoveryEnv::new();
    let script = r#"printf 'start\n' >> "$START_LOG"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{}}}\n' "$id" ;;
    *'"tools/list"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"echo","inputSchema":{"type":"object"}}]}}\n' "$id" ;;
    *'"tools/call"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"ready"}]}}\n' "$id" ;;
  esac
done"#;
    let starts = home._home.path().join("starts");
    std::fs::write(
        home._home.path().join("mcp.json"),
        json!({"servers":{"peer":{"command":"/bin/sh","args":["-c",script],"shared":false,"env":{"START_LOG":starts}}}}).to_string(),
    )
    .unwrap();
    let server = crate::server::Server::new(Arc::new(MetadataOnlyProvider));
    let runtime = crate::server::runtime::ServerRuntime::from_server(&server);
    let socket = home._runtime.path().join("mcp.sock");
    let listener = crate::transport::Listener::bind(&socket).unwrap();
    let accept = runtime.spawn_main_accept_loop(listener);
    let client = crate::transport::Stream::connect(&socket).await.unwrap();
    let (read, mut write) = client.into_split();
    let mut read = BufReader::new(read);
    write
        .write_all(
            format!(
                "{}\n",
                json!({"type":"subscribe","id":1,"working_dir":home._home.path()})
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let (mut subscribed, mut catalog_ready) = (false, false);
    while !subscribed || !catalog_ready {
        let event = receive(&mut read).await;
        assert_ne!(event["type"], "error", "{event}");
        subscribed |= event["type"] == "done" && event["id"] == 1;
        catalog_ready |= event["type"] == "mcp_status"
            && event["servers"]
                .as_array()
                .is_some_and(|servers| servers.contains(&json!("peer:1")));
    }
    let session_id = server.sessions.read().await.keys().next().unwrap().clone();
    let registry = server.sessions.tool_registry(&session_id).unwrap();
    let (disconnected, _) = registry
        .mcp_runtime_command(&["disconnect".into(), "peer".into()])
        .await
        .unwrap();
    assert_eq!(disconnected["servers"][0]["status"], "not connected");
    assert!(
        !registry
            .tool_names()
            .await
            .iter()
            .any(|name| name.starts_with("mcp__peer__"))
    );

    let viewer = crate::transport::Stream::connect(&socket).await.unwrap();
    let (viewer_read, mut viewer_write) = viewer.into_split();
    let mut viewer_read = BufReader::new(viewer_read);
    viewer_write
        .write_all(
            format!(
                "{}\n",
                json!({"type":"subscribe","id":2,"working_dir":home._home.path()})
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let (mut subscribed, mut catalog_ready) = (false, false);
    while !subscribed || !catalog_ready {
        let event = receive(&mut viewer_read).await;
        assert_ne!(event["type"], "error", "{event}");
        subscribed |= event["type"] == "done" && event["id"] == 2;
        catalog_ready |= event["type"] == "mcp_status"
            && event["servers"]
                .as_array()
                .is_some_and(|servers| servers.contains(&json!("peer:1")));
    }
    let viewer_id = server
        .sessions
        .read()
        .await
        .keys()
        .find(|id| *id != &session_id)
        .unwrap()
        .clone();
    let viewer_registry = server.sessions.tool_registry(&viewer_id).unwrap();
    // Cached status can precede startup; a real call confirms the viewer's child is ready.
    let ready = viewer_registry
        .execute(
            "mcp__peer__echo",
            json!({}),
            crate::tool::ToolContext {
                session_id: viewer_id,
                message_id: "ready".into(),
                tool_call_id: "ready".into(),
                working_dir: Some(home._home.path().to_path_buf()),
                stdin_request_tx: None,
                graceful_shutdown_signal: None,
                execution_mode: crate::tool::ToolExecutionMode::Direct,
            },
        )
        .await
        .unwrap();
    assert_eq!(ready.output, "ready");
    let launches_before = std::fs::read_to_string(&starts).unwrap().lines().count();
    viewer_write
        .write_all(
            format!(
                "{}\n",
                json!({"type":"resume_session","id":3,"session_id":session_id})
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    loop {
        let event = receive(&mut viewer_read).await;
        assert_ne!(event["type"], "error", "{event}");
        if event["type"] == "done" && event["id"] == 3 {
            break;
        }
    }
    // Done precedes the handler's return; ping waits for its remaining work.
    viewer_write
        .write_all(b"{\"type\":\"ping\",\"id\":4}\n")
        .await
        .unwrap();
    loop {
        let event = receive(&mut viewer_read).await;
        if event["type"] == "pong" && event["id"] == 4 {
            break;
        }
    }
    let names = registry.tool_names().await;
    let (after, _) = registry.mcp_runtime_command(&[]).await.unwrap();
    let launches = std::fs::read_to_string(starts).unwrap();
    drop((write, read, viewer_write, viewer_read));
    runtime.shutdown().await;
    accept.await.unwrap();
    assert!(
        !names.iter().any(|name| name.starts_with("mcp__peer__")),
        "attachment restored disconnected tools: {names:?}"
    );
    assert_eq!(after["servers"][0]["status"], "not connected");
    assert_eq!(
        launches.lines().count(),
        launches_before,
        "attachment restarted the server"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn blocked_mcp_reconnect_keeps_socket_controls_and_requester_identity() {
    let _env = crate::storage::lock_test_env();
    let home = IsolatedReloadRecoveryEnv::new();
    let started = home._home.path().join("started");
    let release = home._home.path().join("release");
    assert!(
        std::process::Command::new("mkfifo")
            .args([&started, &release])
            .status()
            .unwrap()
            .success()
    );
    let script = r#"while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*)
      printf '%s\n' "$YARAN_SESSION_ID" > "$START_PIPE"
      IFS= read -r gate < "$RELEASE_PIPE"
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{}}}\n' "$id" ;;
    *'"tools/list"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[]}}\n' "$id" ;;
  esac
done"#;
    std::fs::write(home._home.path().join("mcp.json"),json!({"servers":{"peer":{"command":"/bin/sh","args":["-c",script],"disabled":true,"shared":false,"env":{"START_PIPE":started,"RELEASE_PIPE":release}}}}).to_string()).unwrap();
    let server = crate::server::Server::new(Arc::new(MetadataOnlyProvider));
    let runtime = crate::server::runtime::ServerRuntime::from_server(&server);
    let socket = home._runtime.path().join("mcp.sock");
    let listener = crate::transport::Listener::bind(&socket).unwrap();
    let accept = runtime.spawn_main_accept_loop(listener);
    let client = crate::transport::Stream::connect(&socket).await.unwrap();
    let (read, mut write) = client.into_split();
    let mut read = BufReader::new(read);
    write.write_all(format!("{}\n",json!({"type":"subscribe","id":1,"working_dir":home._home.path(),"terminal_env":[["YARAN_SESSION_ID","window-a"]]})).as_bytes()).await.unwrap();
    loop {
        let event = receive(&mut read).await;
        if event["type"] == "done" && event["id"] == 1 {
            break;
        }
        assert_ne!(event["type"], "error", "{event}");
    }
    let session_id = server.sessions.read().await.keys().next().unwrap().clone();
    let registry = server.sessions.tool_registry(&session_id).unwrap();
    let viewer = crate::transport::Stream::connect(&socket).await.unwrap();
    let (viewer_read, mut viewer_write) = viewer.into_split();
    let mut viewer_read = BufReader::new(viewer_read);
    viewer_write.write_all(format!("{}\n",json!({"type":"subscribe","id":2,"working_dir":home._home.path(),"terminal_env":[["YARAN_SESSION_ID","window-b"]]})).as_bytes()).await.unwrap();
    loop {
        let event = receive(&mut viewer_read).await;
        if event["type"] == "done" && event["id"] == 2 {
            break;
        }
        assert_ne!(event["type"], "error", "{event}");
    }
    viewer_write
        .write_all(
            format!(
                "{}\n",
                json!({"type":"resume_session","id":3,"session_id":session_id})
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    loop {
        let event = receive(&mut viewer_read).await;
        if event["type"] == "done" && event["id"] == 3 {
            break;
        }
        assert_ne!(event["type"], "error", "{event}");
    }
    viewer_write
        .write_all(b"{\"type\":\"ping\",\"id\":10}\n")
        .await
        .unwrap();
    loop {
        let event = receive(&mut viewer_read).await;
        if event["type"] == "pong" && event["id"] == 10 {
            break;
        }
    }
    let started_read =
        tokio::task::spawn_blocking(move || std::fs::read_to_string(started).unwrap());
    write.write_all(b"{\"type\":\"runtime_command\",\"id\":4,\"command\":\"mcp\",\"args\":[\"reconnect\",\"peer\"]}\n").await.unwrap();
    let identity = tokio::time::timeout(Duration::from_secs(5), started_read)
        .await
        .unwrap()
        .unwrap();
    write.write_all(b"{\"type\":\"runtime_command\",\"id\":5,\"command\":\"mcp\",\"args\":[\"inspect\"]}\n{\"type\":\"ping\",\"id\":6}\n{\"type\":\"cancel\",\"id\":7}\n{\"type\":\"prepare_disconnect\",\"id\":8}\n").await.unwrap();
    let mut received = std::collections::BTreeSet::new();
    let responsive = tokio::time::timeout(Duration::from_secs(2), async {
        while received.len() < 4 {
            let event = receive(&mut read).await;
            if let Some(id) = event["id"].as_u64()
                && matches!(
                    (event["type"].as_str(), id),
                    (Some("runtime_command_result"), 5)
                        | (Some("pong"), 6)
                        | (Some("ack"), 7)
                        | (Some("done"), 8)
                )
            {
                received.insert(id);
            }
        }
    })
    .await;
    // Release even on a failed responsiveness check, so the baseline cleans up.
    std::fs::write(release, b"continue\n").unwrap();
    let result = loop {
        let event = receive(&mut read).await;
        if event["type"] == "runtime_command_result" && event["id"] == 4 {
            break event;
        }
    };
    registry
        .mcp_runtime_command(&["disconnect".into(), "peer".into()])
        .await
        .unwrap();
    drop((write, read, viewer_write, viewer_read));
    runtime.shutdown().await;
    accept.await.unwrap();
    assert!(
        responsive.is_ok(),
        "blocked reconnect prevented controls: {received:?}"
    );
    assert_eq!(identity, "window-a\n");
    assert_eq!(result["data"]["session_id"], session_id);
}
