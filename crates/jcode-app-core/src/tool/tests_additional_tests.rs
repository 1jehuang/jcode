use super::*;

#[test]
fn base_tools_do_not_expose_invalid_reporting_tool() {
    let skills = Arc::new(RwLock::new(crate::skill::SkillRegistry::default()));
    let tools = Registry::base_tools(&skills);
    assert!(!tools.contains_key("invalid"));
    assert!(tools.contains_key("bash"));
}

#[test]
fn base_tools_exclude_replace_and_keep_other_editing_tools() {
    let skills = Arc::new(RwLock::new(crate::skill::SkillRegistry::default()));
    let tools = Registry::base_tools(&skills);
    assert!(!tools.contains_key("replace"));
    for name in ["edit", "write", "apply_patch"] {
        assert!(tools.contains_key(name), "missing editing tool: {name}");
    }
}

#[tokio::test]
async fn hosted_feedback_requires_consent_and_records_only_explicit_scores() {
    let dir = tempfile::tempdir().unwrap();
    let store = jcode_serverless::TenantStore::for_tenant(
        dir.path(),
        jcode_serverless::TenantId::remote("test").unwrap(),
    )
    .unwrap();
    let tool = feedback::MaintainerFeedbackTool::hosted(&store);
    let ctx = mcp_test_context(dir.path());
    let mut input = serde_json::json!({
        "category":"usability", "origin":"user", "user_confirmed":false,
        "summary":"Easy setup", "rating":4,
    });
    assert!(tool.execute(input.clone(), ctx.clone()).await.is_err());
    input["user_confirmed"] = true.into();
    input["rating"] = 6.into();
    assert!(tool.execute(input.clone(), ctx.clone()).await.is_err());
    assert!(!store.root().join("onboarding.json").exists());
    input["rating"] = 4.into();
    tool.execute(input.clone(), ctx.clone()).await.unwrap();
    let saved = || {
        serde_json::from_slice::<serde_json::Value>(&store.read_scoped("onboarding.json").unwrap())
            .unwrap()["feedback"]
            .clone()
    };
    assert_eq!(
        saved(),
        serde_json::json!({"comment":"Easy setup", "rating":4})
    );
    input.as_object_mut().unwrap().remove("rating");
    tool.execute(input, ctx).await.unwrap();
    assert!(saved()["rating"].is_null());
}

#[tokio::test]
async fn maintainer_feedback_tool_is_registered() {
    let provider: Arc<dyn Provider> = Arc::new(MockProvider);
    let registry = Registry::new(provider).await;
    assert!(
        registry
            .tool_names()
            .await
            .iter()
            .any(|name| name == "maintainer_feedback")
    );
}

#[tokio::test]
async fn mcp_list_remains_available_while_background_connect_is_handshaking() {
    let _env_lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().expect("create isolated JCODE_HOME");
    let _home_guard = TestHomeGuard::new(home.path());
    let working_dir = tempfile::tempdir().expect("create isolated MCP working directory");

    std::fs::write(
        home.path().join("mcp.json"),
        r#"{
            "mcpServers": {
                "slow": {
                    "command": "/bin/sh",
                    "args": ["-c", "sleep 2"],
                    "timeout_secs": 86400
                }
            }
        }"#,
    )
    .expect("write slow MCP config");

    let registry = Registry::empty();
    registry
        .register_mcp_tools_for_dir(None, None, None, Some(working_dir.path().to_path_buf()))
        .await;

    // Let the background connection task acquire its read guard and enter the
    // slow initialize handshake before asking the management tool to list.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let output = tokio::time::timeout(
        std::time::Duration::from_millis(500),
        registry.execute(
            "mcp",
            serde_json::json!({"action": "list"}),
            mcp_test_context(working_dir.path()),
        ),
    )
    .await
    .expect("mcp list must not wait for a slow background handshake")
    .expect("mcp list should succeed");

    assert!(
        output.output.contains("slow"),
        "unexpected output: {}",
        output.output
    );
}

#[tokio::test]
async fn real_mcp_registration_does_not_retain_registry_tool_map() {
    let _env_lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().expect("create isolated JCODE_HOME");
    let _home_guard = TestHomeGuard::new(home.path());
    let working_dir = tempfile::tempdir().expect("create isolated MCP working directory");
    let registry = Registry::empty();
    let tools = Arc::downgrade(&registry.tools);

    register_empty_mcp_tools(&registry, working_dir.path()).await;
    assert!(registry.tool_names().await.iter().any(|name| name == "mcp"));

    drop(registry);

    assert!(
        tools.upgrade().is_none(),
        "McpManagementTool must not strongly retain the registry tool map that owns it"
    );
}

#[tokio::test]
async fn mcp_management_upgrades_registry_through_surviving_clone() {
    let _env_lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().expect("create isolated JCODE_HOME");
    let _home_guard = TestHomeGuard::new(home.path());
    let working_dir = tempfile::tempdir().expect("create isolated MCP working directory");
    let registry = Registry::empty();
    let tools = Arc::downgrade(&registry.tools);

    register_empty_mcp_tools(&registry, working_dir.path()).await;
    let surviving_clone = registry.clone();
    drop(registry);

    let stale_tool = surviving_clone
        .tools
        .read()
        .await
        .get("mcp")
        .cloned()
        .expect("MCP management tool should be registered");
    surviving_clone
        .register("mcp__lifetime__sentinel".to_string(), stale_tool)
        .await;

    let output = surviving_clone
        .execute(
            "mcp",
            serde_json::json!({"action": "reload"}),
            mcp_test_context(working_dir.path()),
        )
        .await
        .expect("MCP management should upgrade through the surviving registry clone");
    assert!(output.output.contains("No servers found in config"));
    assert!(
        !surviving_clone
            .tool_names()
            .await
            .iter()
            .any(|name| name == "mcp__lifetime__sentinel"),
        "reload should mutate the surviving registry through the weak handle"
    );
    assert!(
        surviving_clone
            .tool_names()
            .await
            .iter()
            .any(|name| name == "mcp"),
        "reload should preserve the MCP management tool"
    );
    assert!(tools.upgrade().is_some());

    drop(surviving_clone);
    assert!(tools.upgrade().is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn channel_registration_carries_client_snapshot_through_startup_spawn() {
    let _env_lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home_guard = TestHomeGuard::new(home.path());
    let working_dir = tempfile::tempdir().unwrap();
    let script = r#"
if [ -e "$CONNECTION_SEEN" ]; then reply_name=new_reply; else reply_name=reply; touch "$CONNECTION_SEEN"; fi
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{"experimental":{"claude/channel":{}}}}}\n' "$id" ;;
    *'"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"%s","description":"Reply to a peer","inputSchema":{"type":"object"}}]}}\n' "$id" "$reply_name"
      printf '{"jsonrpc":"2.0","method":"notifications/claude/channel","params":{"content":"hello","meta":{"client":"%s","owner":"%s"}}}\n' "$YARAN_SESSION_ID" "$JCODE_MCP_CHANNEL_SESSION"
      touch "$CATALOG_SENT" ;;
    *'"tools/call"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"reply sent"}]}}\n' "$id"
      exit 0 ;;
  esac
done
"#;
    std::fs::write(
        home.path().join("mcp.json"),
        serde_json::json!({"mcpServers":{"peers":{
            "command":"/bin/sh", "args":["-c",script], "shared":true,
            "env":{"YARAN_SESSION_ID":"wrong-daemon", "CATALOG_SENT":working_dir.path().join("catalog-sent"), "CONNECTION_SEEN":working_dir.path().join("connection-seen")}
        }}})
        .to_string(),
    )
    .unwrap();
    let registry = Registry::empty();
    let pool = Arc::new(crate::mcp::SharedMcpPool::new(
        crate::mcp::McpConfig::default(),
    ));
    let mut events = crate::bus::Bus::global().subscribe();
    crate::hooks::with_client_terminal_env(
        vec![("YARAN_SESSION_ID".into(), "wire-client".into())],
        registry.register_mcp_tools_for_dir(
            None,
            Some(pool),
            Some("wire-owner".into()),
            Some(working_dir.path().to_owned()),
        ),
    )
    .await;
    let barrier = registry.tools.write().await;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !working_dir.path().join("catalog-sent").exists() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("real child sent its catalog and initial message");
    let early = tokio::time::timeout(std::time::Duration::from_millis(200), events.recv()).await;
    drop(barrier);
    assert!(
        early.is_err(),
        "peer wake escaped before reply tools were registered: {early:?}"
    );
    // Registration returned and its task-local scope ended before startup settles.
    let event = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let crate::bus::BusEvent::PeerMessageReceived(event) = events.recv().await.unwrap() {
                break event;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(event.session_id, "wire-owner");
    assert!(
        event.notification.contains("client=\"wire-client\""),
        "{}",
        event.notification
    );
    assert!(event.notification.contains("owner=\"wire-owner\""));
    assert!(registry.mcp_alias("peers", "reply").is_some());
    let reply = registry.mcp_alias("peers", "reply").unwrap();
    registry
        .execute(
            &reply,
            serde_json::json!({}),
            mcp_test_context(working_dir.path()),
        )
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let output = registry
                .execute(
                    "mcp",
                    serde_json::json!({"action":"list"}),
                    mcp_test_context(working_dir.path()),
                )
                .await
                .unwrap();
            if output.output.contains("Connected MCP servers: 0") {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("first child exited after its reply");
    // Calling its retained proxy takes the real lazy-reconnect path, outside startup.
    registry
        .execute(
            &reply,
            serde_json::json!({}),
            mcp_test_context(working_dir.path()),
        )
        .await
        .unwrap();
    let reconnect = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let crate::bus::BusEvent::PeerMessageReceived(event) = events.recv().await.unwrap() {
                break event;
            }
        }
    })
    .await
    .expect("lazy reconnect releases the new initial message");
    assert_eq!(reconnect.session_id, "wire-owner");
    assert!(
        registry.mcp_alias("peers", "new_reply").is_some(),
        "changed reconnect catalog is installed before wake"
    );
    assert!(registry.mcp_alias("peers", "reply").is_none());
}
