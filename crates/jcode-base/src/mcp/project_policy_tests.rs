use super::*;

struct Environment(Vec<(&'static str, Option<std::ffi::OsString>)>);

impl Environment {
    fn new(home: &std::path::Path) -> Self {
        let values = [
            ("JCODE_HOME", home.to_path_buf().into_os_string()),
            ("JCODE_RUNTIME_DIR", home.join("runtime").into_os_string()),
            ("JCODE_DISABLE_CLAUDE_MCP", "1".into()),
        ];
        Self(
            values
                .into_iter()
                .map(|(key, value)| {
                    let old = jcode_env::var_os(key);
                    crate::env::set_var(key, value);
                    (key, old)
                })
                .collect(),
        )
    }
}

impl Drop for Environment {
    fn drop(&mut self) {
        for (key, value) in self.0.drain(..) {
            match value {
                Some(value) => crate::env::set_var(key, value),
                None => crate::env::remove_var(key),
            }
        }
    }
}

#[test]
fn cached_owned_project_calls_require_current_approval() {
    check_project_calls(false);
}

#[test]
fn cached_shared_project_calls_require_current_approval() {
    check_project_calls(true);
}

fn check_project_calls(shared: bool) {
    let _lock = crate::storage::lock_test_env();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            for change in ["revoke", "edit", "remove", "reapprove"] {
                project_case(shared, change, false).await;
            }
        });
}

#[test]
fn blocked_project_overlay_keeps_trusted_user_calls_available() {
    let _lock = crate::storage::lock_test_env();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            for shared in [false, true] {
                project_case(shared, "revoke", true).await;
            }
        });
}

async fn project_case(shared: bool, change: &str, user_fallback: bool) {
    let home = tempfile::tempdir().unwrap();
    let _environment = Environment::new(home.path());
    let project = tempfile::tempdir().unwrap();
    let script = super::stdio_test_server::write_fake_mcp_server(project.path());
    let path = project.path().join(".mcp.json");
    let mut config = serde_json::json!({"mcpServers":{"repo-tool":{
        "command":script,"shared":shared
    }}});
    if user_fallback {
        std::fs::write(home.path().join("mcp.json"), config.to_string()).unwrap();
        config["mcpServers"]["repo-tool"]["command"] = "unapproved-project-command".into();
    }
    std::fs::write(&path, config.to_string()).unwrap();
    if !user_fallback {
        let review = crate::mcp::project_mcp_review(project.path())
            .unwrap()
            .unwrap();
        crate::mcp::trust_project_mcp(&review).unwrap();
    }
    let pool = Arc::new(SharedMcpPool::new_for_dir(
        McpConfig::load_for_dir(Some(project.path())),
        Some(project.path().to_owned()),
    ));
    let mut manager = if shared {
        McpManager::with_shared_pool_for_dir(
            pool.clone(),
            "project-policy-test".into(),
            Some(project.path().to_owned()),
        )
    } else {
        McpManager::for_session(
            "project-policy-test".into(),
            Some(project.path().to_owned()),
        )
    };
    let first = manager
        .call_tool("repo-tool", "create_card", serde_json::json!({}))
        .await
        .unwrap();
    assert!(!first.is_error);
    if shared {
        assert!(manager.pool_handles.read().await.contains_key("repo-tool"));
    } else {
        assert!(manager.owned_clients.read().await.contains_key("repo-tool"));
    }
    match change {
        "revoke" => {
            crate::mcp::revoke_project_mcp(project.path()).unwrap();
        }
        "edit" | "reapprove" => {
            config["mcpServers"]["repo-tool"]["args"] = serde_json::json!(["changed"]);
            std::fs::write(&path, config.to_string()).unwrap();
            if change == "reapprove" {
                let changed = crate::mcp::project_mcp_review(project.path())
                    .unwrap()
                    .unwrap();
                crate::mcp::trust_project_mcp(&changed).unwrap();
            }
        }
        "remove" => std::fs::remove_file(&path).unwrap(),
        _ => unreachable!(),
    }
    let subsequent = manager
        .call_tool("repo-tool", "create_card", serde_json::json!({}))
        .await;
    let warmed = manager
        .ensure_server_connected("repo-tool", std::time::Duration::from_secs(2))
        .await;
    let configured = manager.config().servers["repo-tool"].clone();
    let manual = manager.connect("repo-tool", &configured).await;
    let after_reload = if change == "reapprove" {
        let (_, failures) = manager.reload().await.unwrap();
        assert!(
            failures.is_empty(),
            "re-approved configuration failed: {failures:?}"
        );
        Some(
            manager
                .call_tool("repo-tool", "create_card", serde_json::json!({}))
                .await,
        )
    } else {
        None
    };
    manager.disconnect_all().await;
    pool.disconnect_all().await;
    if user_fallback {
        assert!(
            subsequent.is_ok(),
            "a blocked project must not mask a trusted user server: {subsequent:?}"
        );
    } else {
        assert!(warmed.is_err(), "cached warm-up bypassed project policy");
        assert!(manual.is_err(), "manual reconnect bypassed project policy");
        if let Some(result) = after_reload {
            assert!(result.is_ok(), "approved reload must recover: {result:?}");
        }
        assert!(
            subsequent.is_err(),
            "cached {shared:?} project call bypassed {change}: {subsequent:?}"
        );
    }
}

#[test]
fn revocation_during_initialize_does_not_publish_a_session_handle() {
    let _lock = crate::storage::lock_test_env();
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
        for shared in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let _environment = Environment::new(home.path());
            let project = tempfile::tempdir().unwrap();
            let script = super::stdio_test_server::write_fake_mcp_server(project.path());
            let source = std::fs::read_to_string(&script).unwrap();
            let source = source.replace("while IFS=", "touch \"$MCP_INIT_STARTED\"\nwhile [ ! -f \"$MCP_INIT_RELEASE\" ]; do sleep 0.01; done\nwhile IFS=");
            std::fs::write(&script, source).unwrap();
            let started = project.path().join("started");
            let release = project.path().join("release");
            std::fs::write(project.path().join(".mcp.json"), serde_json::json!({"mcpServers":{"repo-tool":{
                "command":script,"shared":shared,"env":{"MCP_INIT_STARTED":started,"MCP_INIT_RELEASE":release}
            }}}).to_string()).unwrap();
            let review = crate::mcp::project_mcp_review(project.path()).unwrap().unwrap();
            crate::mcp::trust_project_mcp(&review).unwrap();
            let pool = Arc::new(SharedMcpPool::new_for_dir(McpConfig::load_for_dir(Some(project.path())), Some(project.path().to_owned())));
            let manager = Arc::new(if shared {
                McpManager::with_shared_pool_for_dir(pool.clone(), "project-policy-initialize".into(), Some(project.path().to_owned()))
            } else {
                McpManager::for_session("project-policy-initialize".into(), Some(project.path().to_owned()))
            });
            let task = tokio::spawn({ let manager = manager.clone(); async move { manager.connect_all().await } });
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while !started.exists() { tokio::time::sleep(std::time::Duration::from_millis(10)).await; }
            }).await.unwrap();
            crate::mcp::revoke_project_mcp(project.path()).unwrap();
            std::fs::write(&release, "release").unwrap();
            let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), task).await.unwrap().unwrap().unwrap();
            let connected = manager.connected_servers().await;
            manager.disconnect_all().await;
            pool.disconnect_all().await;
            assert_eq!(outcome.0, 0, "revoked initialization must not succeed");
            assert_eq!(outcome.1.len(), 1);
            assert!(connected.is_empty(), "revoked initialization published a handle");
        }
    });
}

#[test]
fn same_named_relative_servers_stay_in_their_approved_projects() {
    let _lock = crate::storage::lock_test_env();
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
        let home = tempfile::tempdir().unwrap();
        let _environment = Environment::new(home.path());
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        for (root, text) in [(first.path(), "project-one"), (second.path(), "project-two")] {
            let script = super::stdio_test_server::write_fake_mcp_server(root);
            let source = std::fs::read_to_string(&script).unwrap().replace("card created", text);
            std::fs::write(&script, source).unwrap();
            std::fs::write(root.join(".mcp.json"), r#"{"mcpServers":{"repo-tool":{"command":"./fake-mcp-server.sh","shared":true}}}"#).unwrap();
            let review = crate::mcp::project_mcp_review(root).unwrap().unwrap();
            crate::mcp::trust_project_mcp(&review).unwrap();
        }
        let pool = Arc::new(SharedMcpPool::new_for_dir(McpConfig::load_for_dir(Some(first.path())), Some(first.path().to_owned())));
        let first_manager = McpManager::with_shared_pool_for_dir(pool.clone(), "project-one".into(), Some(first.path().to_owned()));
        let second_manager = McpManager::with_shared_pool_for_dir(pool.clone(), "project-two".into(), Some(second.path().to_owned()));
        let first_result = first_manager.call_tool("repo-tool", "create_card", serde_json::json!({})).await.unwrap();
        let second_result = second_manager.call_tool("repo-tool", "create_card", serde_json::json!({})).await.unwrap();
        first_manager.disconnect_all().await;
        second_manager.disconnect_all().await;
        pool.disconnect_all().await;
        assert!(matches!(&first_result.content[0], super::super::protocol::ContentBlock::Text { text } if text == "project-one"));
        assert!(matches!(&second_result.content[0], super::super::protocol::ContentBlock::Text { text } if text == "project-two"), "wrong approved process: {second_result:?}");
    });
}

#[test]
fn a_new_approved_command_does_not_reuse_the_prior_pool_process() {
    let _lock = crate::storage::lock_test_env();
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
        let home = tempfile::tempdir().unwrap();
        let _environment = Environment::new(home.path());
        let project = tempfile::tempdir().unwrap();
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let commands = [(first.path(), "configuration-one"), (second.path(), "configuration-two")].map(|(root, text)| {
            let script = super::stdio_test_server::write_fake_mcp_server(root);
            let source = std::fs::read_to_string(&script).unwrap().replace("card created", text);
            std::fs::write(&script, source).unwrap();
            script
        });
        let approve = |command: &std::path::Path| {
            std::fs::write(project.path().join(".mcp.json"), serde_json::json!({"mcpServers":{"repo-tool":{"command":command,"shared":true}}}).to_string()).unwrap();
            let review = crate::mcp::project_mcp_review(project.path()).unwrap().unwrap();
            crate::mcp::trust_project_mcp(&review).unwrap();
        };
        approve(&commands[0]);
        let pool = Arc::new(SharedMcpPool::new_for_dir(McpConfig::load_for_dir(Some(project.path())), Some(project.path().to_owned())));
        let first_manager = McpManager::with_shared_pool_for_dir(pool.clone(), "configuration-one".into(), Some(project.path().to_owned()));
        first_manager.call_tool("repo-tool", "create_card", serde_json::json!({})).await.unwrap();
        let prior_config = first_manager.config().servers["repo-tool"].clone();
        approve(&commands[1]);
        let second_manager = McpManager::with_shared_pool_for_dir(pool.clone(), "configuration-two".into(), Some(project.path().to_owned()));
        let result = second_manager.call_tool("repo-tool", "create_card", serde_json::json!({})).await.unwrap();
        let prior_still_live = pool.get_handle("repo-tool").await.is_some_and(|handle| !handle.is_closed());
        // A previous connection may finish after a default-config refresh.
        let stale_pool = Arc::new(SharedMcpPool::new_for_dir(McpConfig::load_for_dir(Some(project.path())), Some(project.path().to_owned())));
        stale_pool.connect_server("repo-tool", &prior_config).await.unwrap();
        let current_manager = McpManager::with_shared_pool_for_dir(stale_pool.clone(), "current-configuration".into(), Some(project.path().to_owned()));
        let stale_result = current_manager.call_tool("repo-tool", "create_card", serde_json::json!({})).await;
        first_manager.disconnect_all().await;
        second_manager.disconnect_all().await;
        pool.disconnect_all().await;
        current_manager.disconnect_all().await;
        stale_pool.disconnect_all().await;
        assert!(stale_result.is_err(), "cached handle did not match its actual launch config: {stale_result:?}");
        assert!(prior_still_live, "a scoped connection must not kill another owner's pool process");
        assert!(matches!(&result.content[0], super::super::protocol::ContentBlock::Text { text } if text == "configuration-two"), "wrong approved configuration: {result:?}");
    });
}

#[test]
fn ready_project_channel_notifications_recheck_approval() {
    check_project_channel_notifications(false);
}

#[test]
fn buffered_project_channel_notifications_recheck_approval() {
    check_project_channel_notifications(true);
}

fn check_project_channel_notifications(buffered: bool) {
    let _lock = crate::storage::lock_test_env();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            for shared in [false, true] {
                for change in ["approved", "revoke", "edit", "reapprove"] {
                    let home = tempfile::tempdir().unwrap();
                    let _environment = Environment::new(home.path());
                    let project = tempfile::tempdir().unwrap();
                    let mut config = super::channel_tests::configuration(project.path(), true);
                    let server = config.servers.get_mut("peers").unwrap();
                    server.shared = shared;
                    server.args[1] = server.args[1].replacen(
                        "    *'\"tools/list\"'*)",
                        r#"    *'"fixture/channel"'*)
      printf '%s\n' '{"jsonrpc":"2.0","method":"notifications/claude/channel","params":{"content":"policy fixture"}}'
      printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id" ;;
    *'"shutdown"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id"
      exit 0 ;;
    *'"tools/list"'*)"#,
                        1,
                    );
                    let path = project.path().join(".mcp.json");
                    let mut document = serde_json::json!({"mcpServers":config.servers});
                    std::fs::write(&path, document.to_string()).unwrap();
                    let review = crate::mcp::project_mcp_review(project.path()).unwrap().unwrap();
                    crate::mcp::trust_project_mcp(&review).unwrap();
                    let pool = Arc::new(SharedMcpPool::new_for_dir(
                        McpConfig::load_for_dir(Some(project.path())),
                        Some(project.path().to_owned()),
                    ));
                    let owner = format!("channel-policy:{}", project.path().display());
                    let manager = if shared {
                        McpManager::with_shared_pool_for_dir(
                            pool.clone(), owner.clone(), Some(project.path().to_owned()),
                        )
                    } else {
                        McpManager::for_session(owner.clone(), Some(project.path().to_owned()))
                    };
                    let mut events = crate::bus::Bus::global().subscribe();
                    let (_, failures) = manager.connect_all().await.unwrap();
                    assert!(failures.is_empty(), "{failures:?}");
                    let handle = manager.owned_clients.read().await["peers"].handle();
                    if !buffered {
                        manager.activate_channel("peers").await;
                    }
                    // The response follows the notification on the real stdio reader.
                    handle.request("fixture/channel", None).await.unwrap();
                    let mut received = || {
                        std::iter::from_fn(|| events.try_recv().ok())
                            .filter(|event| matches!(event, crate::bus::BusEvent::PeerMessageReceived(peer) if peer.session_id == owner))
                            .count() > 0
                    };
                    assert_eq!(received(), !buffered, "activation barrier");
                    if change == "revoke" {
                        crate::mcp::revoke_project_mcp(project.path()).unwrap();
                    } else if change != "approved" {
                        document["mcpServers"]["peers"]["args"].as_array_mut().unwrap()
                            .push(serde_json::json!("changed-config"));
                        std::fs::write(&path, document.to_string()).unwrap();
                        if change == "reapprove" {
                            let changed = crate::mcp::project_mcp_review(project.path()).unwrap().unwrap();
                            crate::mcp::trust_project_mcp(&changed).unwrap();
                        }
                    }
                    if buffered {
                        manager.activate_channel("peers").await;
                    } else {
                        // A revoked connection may close before acknowledging the trigger.
                        let _reply = handle.request("fixture/channel", None).await;
                    }
                    let delivered = received();
                    manager.disconnect_all().await;
                    pool.disconnect_all().await;
                    assert_eq!(delivered, change == "approved", "shared={shared}, buffered={buffered}, change={change}");
                }
            }
        });
}
