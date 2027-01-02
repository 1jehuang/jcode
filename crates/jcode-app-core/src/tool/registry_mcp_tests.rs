//! Purpose: keep shared handshakes owned when an MCP registration is retired.
use super::*;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[test]
fn retired_registration_finishes_shared_startup_without_stale_aliases() {
    let _guard = crate::storage::lock_test_env();
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
    let dir = tempfile::tempdir().unwrap();
    let _home = jcode_env::EnvVarGuard::set("HOME", dir.path());
    let _jcode_home = jcode_env::EnvVarGuard::set("JCODE_HOME", dir.path());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let script = dir.path().join("shared.py");
    std::fs::write(&script, r#"
import json, os, socket, sys
with open(os.environ['STARTS'], 'a') as starts:
    starts.write(os.environ['NAME'] + '\n')
for line in sys.stdin:
    request = json.loads(line)
    method = request.get('method')
    if method == 'initialize':
        result = {'protocolVersion':'2025-06-18', 'capabilities':{'tools':{}}, 'serverInfo':{'name':'shared', 'version':'1'}}
    elif method == 'tools/list':
        with socket.create_connection(('127.0.0.1', int(os.environ['PORT']))) as gate:
            gate.sendall((os.environ['NAME'] + '\n').encode())
            gate.recv(1)
        result = {'tools':[{'name':'echo', 'inputSchema':{'type':'object'}}]}
    elif method == 'tools/call':
        result = {'content':[{'type':'text', 'text':os.environ['NAME']}]}
    else:
        continue
    print(json.dumps({'jsonrpc':'2.0', 'id':request['id'], 'result':result}), flush=True)
"#).unwrap();
    let names = [
        format!("fast_{}", uuid::Uuid::new_v4().simple()),
        format!("slow_{}", uuid::Uuid::new_v4().simple()),
    ];
    let servers: serde_json::Map<String, Value> = names
        .iter()
        .map(|name| {
            (
                name.clone(),
                json!({
                    "command":"python3", "args":["-I",script], "shared":true,
                    "env":{"NAME":name,"STARTS":dir.path().join("starts"),
                        "PORT":listener.local_addr().unwrap().port().to_string()}
                }),
            )
        })
        .collect();
    std::fs::write(
        dir.path().join(".mcp.json"),
        json!({"mcpServers":servers}).to_string(),
    )
    .unwrap();
    let config = crate::mcp::McpConfig::load_for_dir(Some(dir.path()));
    let pool = Arc::new(crate::mcp::SharedMcpPool::new(config.clone()));
    let registry = Registry::empty();
    let (retired_tx, mut retired_rx) = tokio::sync::mpsc::unbounded_channel();
    registry
        .register_mcp_tools_for_dir(
            Some(retired_tx),
            Some(pool.clone()),
            Some("retired".into()),
            Some(dir.path().to_path_buf()),
        )
        .await;
    let mut gates = std::collections::HashMap::new();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        for _ in &names {
            let mut gate = BufReader::new(listener.accept().await.unwrap().0);
            let mut name = String::new();
            gate.read_line(&mut name).await.unwrap();
            gates.insert(name.trim().to_string(), gate.into_inner());
        }
    })
    .await
    .expect("both shared handshakes must reach tools/list");

    let waiter = pool.connect_server(&names[1], &config.servers[&names[1]]);
    tokio::pin!(waiter);
    assert!(
        futures::poll!(&mut waiter).is_pending(),
        "another session waits on the shared leader"
    );
    drop(
        registry
            .prepare_mcp_tools_for_dir(
                None,
                Some(pool.clone()),
                Some("retired".into()),
                Some(dir.path().to_path_buf()),
            )
            .await,
    );

    // Hold publication until the old pump queues its stale-registration check.
    let publication = registry.tools.read().await;
    gates
        .get_mut(&names[0])
        .unwrap()
        .write_all(b"x")
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while registry.tools.try_read().is_ok() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the completed handshake must queue publication");
    drop(publication);
    // FIFO lock admission proves the stale check ran before releasing the slow server.
    drop(registry.tools.write().await);
    let released = gates.get_mut(&names[1]).unwrap().write_all(b"x").await;
    tokio::time::timeout(std::time::Duration::from_secs(3), &mut waiter)
        .await
        .expect("retiring registration must not strand the shared pool waiter")
        .unwrap();
    released.unwrap();
    for name in &names {
        assert!(
            !registry.has_mcp_tools_for_server(name),
            "stale aliases must stay absent"
        );
    }

    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while let Some(event) = retired_rx.recv().await {
            assert!(!matches!(event, crate::protocol::ServerEvent::McpReady { .. }),
                "retired registration must not publish readiness");
        }
    }).await.expect("retired observer must close after owned handshakes drain");
    let other = Registry::empty();
    let (other_tx, mut other_rx) = tokio::sync::mpsc::unbounded_channel();
    other
        .register_mcp_tools_for_dir(
            Some(other_tx),
            Some(pool.clone()),
            Some("other".into()),
            Some(dir.path().to_path_buf()),
        )
        .await;
    for name in &names {
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while !other.has_mcp_tools_for_server(name) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the next session must receive shared tools");
        let result = other
            .execute(
                "mcp_call",
                json!({"server":name,"tool":"echo","arguments":{}}),
                ToolContext {
                    session_id: "other".into(),
                    message_id: "shared".into(),
                    tool_call_id: name.clone(),
                    working_dir: Some(dir.path().to_path_buf()),
                    stdin_request_tx: None,
                    graceful_shutdown_signal: None,
                    execution_mode: ToolExecutionMode::Direct,
                },
            )
            .await
            .unwrap();
        assert!(result.output.contains(name));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("starts"))
                .unwrap()
                .lines()
                .filter(|line| *line == name)
                .count(),
            1,
            "shared process must not restart"
        );
    }
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while let Some(event) = other_rx.recv().await {
            if let crate::protocol::ServerEvent::McpReady { session_id, tool_count, failed_servers } = event {
                assert_eq!(session_id, "other");
                assert_eq!(tool_count, 2);
                assert!(failed_servers.is_empty());
                return;
            }
        }
        panic!("current registration closed before readiness");
    }).await.expect("current registration must publish readiness after shared startup");
    pool.disconnect_all().await;
    });
}
