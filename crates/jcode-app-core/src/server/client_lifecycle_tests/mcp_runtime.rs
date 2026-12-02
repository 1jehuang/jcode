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
