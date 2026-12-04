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

#[cfg(unix)]
async fn mcp_fixture_response(
    reader: &mut BufReader<crate::transport::ReadHalf>,
    writer: &mut crate::transport::WriteHalf,
    request: Value,
    kind: &str,
) -> Value {
    writer
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    loop {
        let event = receive(reader).await;
        assert_ne!(event["type"], "error", "{event}");
        if event["type"] == kind && event["id"] == request["id"] {
            return event;
        }
    }
}

#[cfg(unix)]
async fn accepted_disconnect_finishes_after_requester_leaves(switch_session: bool) {
    let _env = crate::storage::lock_test_env();
    let home = IsolatedReloadRecoveryEnv::new();
    std::fs::write(
        home._home.path().join("config.toml"),
        "[tools]\nmcp_tools = \"eager\"\n",
    )
    .unwrap();
    crate::config::Config::invalidate_cache();
    let entered = home._home.path().join("shutdown-entered");
    let release = home._home.path().join("shutdown-release");
    let launches = home._home.path().join("launches");
    assert!(
        std::process::Command::new("mkfifo")
            .args([&entered, &release])
            .status()
            .unwrap()
            .success()
    );
    let mut release_gate = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&release)
        .unwrap();
    let script = r#"printf '%s\n' "$YARAN_SESSION_ID" >> "$LAUNCHES"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{}}}\n' "$id" ;;
    *'"tools/list"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"echo","inputSchema":{"type":"object"}}]}}\n' "$id" ;;
    *'"tools/call"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"%s"}]}}\n' "$id" "$YARAN_SESSION_ID" ;;
    *'"shutdown"'*) printf '%s\n' "$YARAN_SESSION_ID" > "$ENTERED"; IFS= read -r gate < "$RELEASE" ;;
  esac
done"#;
    std::fs::write(home._home.path().join("mcp.json"), json!({"servers":{"peer":{"command":"/bin/sh","args":["-c",script],"disabled":true,"shared":false,"env":{"ENTERED":entered,"RELEASE":release,"LAUNCHES":launches}}}}).to_string()).unwrap();
    let server = crate::server::Server::new(Arc::new(MetadataOnlyProvider));
    let runtime = crate::server::runtime::ServerRuntime::from_server(&server);
    let socket = home._runtime.path().join("mcp.sock");
    let accept = runtime.spawn_main_accept_loop(crate::transport::Listener::bind(&socket).unwrap());
    let client = crate::transport::Stream::connect(&socket).await.unwrap();
    let (read, mut write) = client.into_split();
    let mut read = BufReader::new(read);
    mcp_fixture_response(&mut read, &mut write, json!({"type":"subscribe","id":1,"working_dir":home._home.path(),"terminal_env":[["YARAN_SESSION_ID","original-window"]]}), "done").await;
    mcp_fixture_response(&mut read, &mut write, json!({"type":"ping","id":2}), "pong").await;
    let original_id = server.sessions.read().await.keys().next().unwrap().clone();
    let original = server.sessions.tool_registry(&original_id).unwrap();
    mcp_fixture_response(
        &mut read,
        &mut write,
        json!({"type":"runtime_command","id":3,"command":"mcp","args":["reconnect","peer"]}),
        "runtime_command_result",
    )
    .await;

    let other_client = crate::transport::Stream::connect(&socket).await.unwrap();
    let (other_read, mut other_write) = other_client.into_split();
    let mut other_read = BufReader::new(other_read);
    mcp_fixture_response(&mut other_read, &mut other_write, json!({"type":"subscribe","id":11,"working_dir":home._home.path(),"terminal_env":[["YARAN_SESSION_ID","other-session"]]}), "done").await;
    mcp_fixture_response(
        &mut other_read,
        &mut other_write,
        json!({"type":"ping","id":12}),
        "pong",
    )
    .await;
    let other_id = server
        .sessions
        .read()
        .await
        .keys()
        .find(|id| *id != &original_id)
        .unwrap()
        .clone();
    let other = server.sessions.tool_registry(&other_id).unwrap();
    mcp_fixture_response(
        &mut other_read,
        &mut other_write,
        json!({"type":"runtime_command","id":13,"command":"mcp","args":["reconnect","peer"]}),
        "runtime_command_result",
    )
    .await;
    let other_names = other.tool_names().await;
    let other_revision = other.user_mcp_changes();

    let observer = crate::transport::Stream::connect(&socket).await.unwrap();
    let (observer_read, mut observer_write) = observer.into_split();
    let mut observer_read = BufReader::new(observer_read);
    mcp_fixture_response(&mut observer_read, &mut observer_write, json!({"type":"subscribe","id":21,"working_dir":home._home.path(),"terminal_env":[["YARAN_SESSION_ID","observer-window"]]}), "done").await;
    mcp_fixture_response(
        &mut observer_read,
        &mut observer_write,
        json!({"type":"resume_session","id":22,"session_id":original_id}),
        "done",
    )
    .await;
    mcp_fixture_response(
        &mut observer_read,
        &mut observer_write,
        json!({"type":"ping","id":23}),
        "pong",
    )
    .await;
    let original_agent = server
        .sessions
        .read()
        .await
        .get(&original_id)
        .unwrap()
        .clone();
    let alias = "mcp__peer__echo";
    for _ in 0..2 {
        assert!(
            original_agent.lock().await.prepare_debug_context().await["prepared_tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == alias),
            "fixture must lock the actual Eager catalog"
        );
    }
    let before = original.user_mcp_changes();
    let entered_read =
        tokio::task::spawn_blocking(move || std::fs::read_to_string(entered).unwrap());
    // Freeze the client's existing 100ms cleanup timer, after real stdio startup.
    tokio::time::pause();
    let keep_clock_paused = tokio::spawn(async {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            tokio::task::yield_now().await;
        }
    });
    write.write_all(b"{\"type\":\"runtime_command\",\"id\":30,\"command\":\"mcp\",\"args\":[\"disconnect\",\"peer\"]}\n").await.unwrap();
    let shutdown_owner = entered_read.await.unwrap();
    let (removed, _) = original.mcp_runtime_command(&[]).await.unwrap();
    assert_ne!(
        removed["servers"][0]["status"], "connected",
        "manager removal must precede the barrier"
    );
    assert!(
        original.has_mcp_tools_for_server("peer"),
        "registry commit must still be pending at the barrier"
    );
    assert_eq!(original.user_mcp_changes(), before);
    let mut requester = Some((read, write));
    if switch_session {
        let (reader, writer) = requester.as_mut().unwrap();
        mcp_fixture_response(
            reader,
            writer,
            json!({"type":"resume_session","id":31,"session_id":other_id}),
            "done",
        )
        .await;
        mcp_fixture_response(reader, writer, json!({"type":"ping","id":32}), "pong").await;
    } else {
        drop(requester.take());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let count = server
                .client_connections
                .read()
                .await
                .values()
                .filter(|info| info.session_id == original_id)
                .count();
            if count == 1 {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "requester transport must close at the pending commit"
            );
            tokio::task::yield_now().await;
        }
    }
    std::io::Write::write_all(&mut release_gate, b"finish\n").unwrap();
    tokio::time::advance(Duration::from_millis(100)).await;
    tokio::time::resume();
    keep_clock_paused.abort();
    let _ = keep_clock_paused.await;
    let notified = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let mut line = String::new();
            if observer_read.read_line(&mut line).await.unwrap() == 0 {
                return false;
            }
            let event: Value = serde_json::from_str(&line).unwrap();
            if event["type"] == "mcp_status" && event["servers"] == json!([]) {
                return true;
            }
        }
    })
    .await
        == Ok(true);
    let mut stale_delivery = false;
    if switch_session {
        let (reader, writer) = requester.as_mut().unwrap();
        writer.write_all(b"{\"type\":\"runtime_command\",\"id\":33,\"command\":\"mcp\",\"args\":[\"inspect\"]}\n").await.unwrap();
        loop {
            let event = receive(reader).await;
            stale_delivery |= event["id"] == 30
                || (event["type"] == "mcp_status" && event["servers"] == json!([]));
            if event["type"] == "runtime_command_result" && event["id"] == 33 {
                assert_eq!(event["data"]["session_id"], other_id);
                break;
            }
        }
    }
    let remains_callable = original.has_mcp_tools_for_server("peer");
    let invalidated = original.user_mcp_changes() > before;
    let remains_eager = original_agent.lock().await.prepare_debug_context().await["prepared_tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tool| tool["name"] == alias);
    let context = |session_id: &str| crate::tool::ToolContext {
        session_id: session_id.into(),
        message_id: "commit-test".into(),
        tool_call_id: "commit-test".into(),
        working_dir: Some(home._home.path().into()),
        stdin_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: crate::tool::ToolExecutionMode::Direct,
    };
    let old_call_fails = original
        .execute(alias, json!({}), context(&original_id))
        .await
        .is_err();
    let launch_count = std::fs::read_to_string(&launches).unwrap().lines().count();
    let other_unchanged =
        other.tool_names().await == other_names && other.user_mcp_changes() == other_revision;
    let other_identity = other
        .execute(alias, json!({}), context(&other_id))
        .await
        .unwrap()
        .output;
    original
        .mcp_runtime_command(&["disconnect".into(), "peer".into()])
        .await
        .unwrap();
    other
        .mcp_runtime_command(&["disconnect".into(), "peer".into()])
        .await
        .unwrap();
    drop(requester.take());
    drop((observer_read, observer_write, other_read, other_write));
    runtime.shutdown().await;
    accept.await.unwrap();
    assert_eq!(shutdown_owner, "original-window\n");
    assert_eq!(
        (
            remains_callable,
            invalidated,
            remains_eager,
            old_call_fails,
            launch_count,
            notified
        ),
        (false, true, false, true, 2, true),
        "accepted disconnect must commit after switch_session={switch_session}"
    );
    assert!(
        other_unchanged,
        "old mutation must never update the newly selected session"
    );
    assert!(
        !stale_delivery,
        "old completion must not reach the newly selected session"
    );
    assert_eq!(other_identity, "other-session");
}

#[cfg(unix)]
#[tokio::test]
async fn mcp_disconnect_commits_after_requester_closes() {
    accepted_disconnect_finishes_after_requester_leaves(false).await;
}

#[cfg(unix)]
#[tokio::test]
async fn mcp_disconnect_commits_after_requester_switches_session() {
    accepted_disconnect_finishes_after_requester_leaves(true).await;
}
