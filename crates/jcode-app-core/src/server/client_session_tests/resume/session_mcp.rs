//! Connected session MCP regressions for live reattachment and management reload.
use super::*;
use serde_json::{Value, json};

pub(super) struct Fixture {
    home: tempfile::TempDir,
    previous: Option<std::ffi::OsString>,
}

impl Fixture {
    pub(super) fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let previous = std::env::var_os("JCODE_HOME");
        crate::env::set_var("JCODE_HOME", home.path());
        std::fs::write(home.path().join("server.sh"), r#"
printf '%s\n' "$SERVER_MARKER" >> "$START_COUNT"
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*)
      echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"fixture","version":"1"}}}' ;;
    *'"tools/list"'*)
      echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"tools":[{"name":"echo","inputSchema":{"type":"object"}}]}}' ;;
    *'"tools/call"'*)
      echo '{"jsonrpc":"2.0","id":'"$id"',"result":{"content":[{"type":"text","text":"'"$SERVER_MARKER"'"}]}}' ;;
  esac
done
"#).unwrap();
        Self { home, previous }
    }

    fn config(&self, name: &str) -> Value {
        json!({"command":"sh", "args":[self.home.path().join("server.sh")],
            "env":{"SERVER_MARKER":name, "START_COUNT":self.home.path().join("starts")}, "shared":false})
    }

    pub(super) fn snapshot(&self, session: &str, name: Option<&str>) {
        crate::session_env::set_session_mcp_servers(
            session,
            name.into_iter()
                .map(|name| (name.to_string(), self.config(name)))
                .collect(),
        );
    }

    pub(super) fn working_dir(&self) -> &str {
        self.home.path().to_str().unwrap()
    }

    pub(super) fn starts(&self, name: &str) -> usize {
        std::fs::read_to_string(self.home.path().join("starts"))
            .unwrap()
            .lines()
            .filter(|line| *line == name)
            .count()
    }

    pub(super) fn reconfigure(&self, session: &str, name: &str) {
        let mut config = self.config(name);
        config["env"]["RECONFIGURED"] = json!("true");
        crate::session_env::set_session_mcp_servers(
            session,
            std::collections::BTreeMap::from([(name.to_string(), config)]),
        );
    }

    pub(super) fn disk_server(&self) {
        std::fs::write(
            self.home.path().join("mcp.json"),
            json!({"servers":{"disk":self.config("disk")}}).to_string(),
        )
        .unwrap();
    }

    pub(super) async fn register(&self, registry: &Registry, session: &str) {
        registry
            .register_mcp_tools_for_dir(
                None,
                Some(Arc::new(crate::mcp::SharedMcpPool::from_default_config())),
                Some(session.to_string()),
                Some(self.home.path().to_path_buf()),
            )
            .await;
    }

    async fn gated_servers(&self, session: &str) -> tokio::net::TcpListener {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let script = self.home.path().join("gated.py");
        std::fs::write(&script, r#"
import json, os, socket, sys
with open(os.environ['START_COUNT'], 'a') as starts:
    starts.write(os.environ['SERVER_MARKER'] + '\n')
for line in sys.stdin:
    request = json.loads(line)
    method = request.get('method')
    if method == 'initialize':
        result = {'protocolVersion':'2025-06-18', 'capabilities':{'tools':{}}, 'serverInfo':{'name':'gated', 'version':'1'}}
    elif method == 'tools/list':
        with socket.create_connection(('127.0.0.1', int(os.environ['BARRIER_PORT']))) as gate:
            gate.recv(1)
        result = {'tools':[{'name':'echo', 'inputSchema':{'type':'object'}}]}
    elif method == 'tools/call':
        result = {'content':[{'type':'text', 'text':os.environ['SERVER_MARKER']}]}
    else:
        continue
    print(json.dumps({'jsonrpc':'2.0', 'id':request['id'], 'result':result}), flush=True)
"#).unwrap();
        crate::session_env::set_session_mcp_servers(session, ["startup_a", "startup_b"]
            .into_iter().map(|name| (name.to_string(), json!({
                "command":"python3", "args":["-I",script],
                "env":{"SERVER_MARKER":name, "START_COUNT":self.home.path().join("starts"),
                    "BARRIER_PORT":listener.local_addr().unwrap().port().to_string()},
                "shared":false,
            }))).collect());
        listener
    }

    pub(super) async fn call(registry: &Registry, session: &str, name: &str) {
        let alias = format!("mcp__{name}__echo");
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while !registry.tool_names().await.contains(&alias) {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("MCP tool must reach the live registry");
        let result = registry
            .execute(&alias, json!({}), Self::context(session))
            .await
            .unwrap();
        assert!(
            result.output.contains(name),
            "tool must call the selected server"
        );
    }

    fn context(session: &str) -> crate::tool::ToolContext {
        crate::tool::ToolContext {
            session_id: session.to_string(),
            message_id: "mcp-regression".into(),
            tool_call_id: uuid::Uuid::new_v4().to_string(),
            working_dir: None,
            stdin_request_tx: None,
            graceful_shutdown_signal: None,
            execution_mode: crate::tool::ToolExecutionMode::Direct,
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(previous) = &self.previous {
            crate::env::set_var("JCODE_HOME", previous);
        } else {
            crate::env::remove_var("JCODE_HOME");
        }
    }
}

#[tokio::test]
async fn reconnect_during_two_pending_mcp_handshakes_keeps_admission_and_progress() {
    use tokio::io::AsyncWriteExt;
    let _guard = crate::storage::lock_test_env();
    let fixture = Fixture::new();
    let session = "session-mcp-startup-reconnect";
    let listener = fixture.gated_servers(session).await;
    let registry = Registry::empty();
    let provider: Arc<dyn Provider> = Arc::new(MockProvider);
    let agent = Arc::new(Mutex::new(build_test_agent_with_id(
        provider,
        registry.clone(),
        session,
        Vec::new(),
    )));
    agent.lock().await.set_working_dir(fixture.working_dir());
    fixture.register(&registry, session).await;
    let gates = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        [
            listener.accept().await.unwrap().0,
            listener.accept().await.unwrap().0,
        ]
    })
    .await
    .unwrap();
    let (events, _rx) = mpsc::unbounded_channel();
    let pool = Arc::new(crate::mcp::SharedMcpPool::from_default_config());
    super::super::super::session_mcp::register(
        &agent,
        &events,
        &pool,
        session,
        Some(fixture.home.path().to_path_buf()),
    )
    .await;
    let admission_free = agent.try_lock().is_ok();
    for mut gate in gates {
        gate.write_all(b"x").await.unwrap();
    }
    Fixture::call(&registry, session, "startup_a").await;
    Fixture::call(&registry, session, "startup_b").await;
    assert!(
        admission_free,
        "manager/network waits must release the agent lock"
    );
    assert_eq!(fixture.starts("startup_a"), 1);
    assert_eq!(fixture.starts("startup_b"), 1);
    crate::session_env::remove_session_env(session);
}

#[tokio::test]
async fn session_mcp_reload_preserves_client_only_and_mixed_servers() {
    let _guard = crate::storage::lock_test_env();
    let fixture = Fixture::new();
    let session = "session-mcp-reload";
    fixture.snapshot(session, Some("client"));
    let registry = Registry::empty();
    fixture.register(&registry, session).await;
    Fixture::call(&registry, session, "client").await;
    for disk in [false, true] {
        if disk {
            fixture.disk_server();
        }
        let result = registry
            .execute("mcp", json!({"action":"reload"}), Fixture::context(session))
            .await
            .unwrap();
        assert!(
            result.output.contains("Reloaded MCP config"),
            "{}",
            result.output
        );
        Fixture::call(&registry, session, "client").await;
        if disk {
            Fixture::call(&registry, session, "disk").await;
        }
        let other = Registry::empty();
        fixture.register(&other, "session-mcp-foreign").await;
        assert!(
            !other
                .tool_names()
                .await
                .iter()
                .any(|name| name.starts_with("mcp__client__"))
        );
    }
    crate::session_env::remove_session_env(session);
}
