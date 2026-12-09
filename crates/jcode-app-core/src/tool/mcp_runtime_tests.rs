use super::*;

struct Environment {
    root: tempfile::TempDir,
    previous: Vec<(&'static str, Option<std::ffi::OsString>)>,
}
impl Environment {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let previous = [
            ("JCODE_HOME", root.path().join("home").into_os_string()),
            (
                "JCODE_RUNTIME_DIR",
                root.path().join("runtime").into_os_string(),
            ),
            ("JCODE_DISABLE_CLAUDE_MCP", "1".into()),
        ]
        .into_iter()
        .map(|(key, value)| {
            let old = jcode_env::var_os(key);
            crate::env::set_var(key, value);
            (key, old)
        })
        .collect();
        std::fs::create_dir_all(root.path().join("home")).unwrap();
        Self { root, previous }
    }
}
impl Drop for Environment {
    fn drop(&mut self) {
        for (key, value) in self.previous.drain(..) {
            match value {
                Some(value) => crate::env::set_var(key, value),
                None => crate::env::remove_var(key),
            }
        }
    }
}

fn server(data: &Value, name: &str) -> Value {
    data["servers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == name)
        .unwrap()
        .clone()
}
fn context(project: &std::path::Path) -> ToolContext {
    ToolContext {
        session_id: "inspection-test".into(),
        message_id: "test".into(),
        tool_call_id: "test".into(),
        working_dir: Some(project.to_owned()),
        stdin_request_tx: None,
        graceful_shutdown_signal: None,
        execution_mode: crate::tool::ToolExecutionMode::Direct,
    }
}

#[test]
fn inspection_preserves_user_fallback_and_redacts_pending_scope_review() {
    let _lock = crate::storage::lock_test_env();
    let env = Environment::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let project = env.root.path().join("project");
        std::fs::create_dir(&project).unwrap();
        std::fs::write(env.root.path().join("home/mcp.json"),json!({"servers":{
            "same":{"command":"trusted-user","disabled":true},
            "off":{"command":"server","args":["--token","-opaque-secret"],"env":{"SECRET":"opaque-environment"},"disabled":true}
        }}).to_string()).unwrap();
        std::fs::write(project.join(".mcp.json"),json!({"mcpServers":{
            "same":{"command":"untrusted-project"},
            "pending":{"command":"server","args":["--password","-opaque-project-secret"]}
        }}).to_string()).unwrap();
        let registry = crate::tool::Registry::empty();
        registry.register_mcp_tools_for_dir(None,None,Some("inspection-test".into()),Some(project.clone())).await;
        let (data,_) = registry.mcp_runtime_command(&[]).await.unwrap();
        let same = server(&data,"same");
        assert_eq!(same["scope"],"user");
        assert_eq!(same["status"],"disabled");
        assert_eq!(same["config_location"],env.root.path().join("home/mcp.json").to_str().unwrap());
        let pending = server(&data,"pending");
        assert_eq!(pending["scope"],"project");
        assert_eq!(pending["source"],".mcp.json");
        assert_eq!(pending["config_location"],project.join(".mcp.json").to_str().unwrap());
        assert_eq!(pending["status"],"needs approval");
        assert_eq!(data["project_approval"]["item_count"],2);
        assert_eq!(data["project_approval"]["scope"],"mcp");
        assert_eq!(data["project_approval"]["trusted"],false);
        let encoded = data.to_string();
        for secret in ["-opaque-secret","opaque-environment","-opaque-project-secret"] {assert!(!encoded.contains(secret),"leaked {secret}: {encoded}");}
        assert!(server(&data,"off")["target"].as_str().unwrap().contains("[redacted]"));
        let output = registry.execute("mcp",json!({"action":"approve_project","root":data["project_approval"]["root"],"digest":data["project_approval"]["digest"]}),context(&project)).await.unwrap();
        assert!(output.output.contains("Unknown action"));
        let review = crate::mcp::project_mcp_review(&project).unwrap().unwrap();
        assert!(!crate::mcp::project_mcp_is_trusted(&review),"model tool must not grant human trust");
    });
}

#[cfg(unix)]
fn peer_script(project: &std::path::Path) -> std::path::PathBuf {
    let path = project.join("peer.sh");
    std::fs::write(&path,r#"while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{}}}\n' "$id" ;;
    *'"tools/list"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"echo","description":"Identity echo","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true,"destructiveHint":false,"openWorldHint":true,"futureHint":"future"}}]}}\n' "$id" ;;
    *'"tools/call"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"%s"}]}}\n' "$id" "$YARAN_SESSION_ID" ;;
  esac
done
"#).unwrap();
    path
}

#[cfg(unix)]
#[test]
fn project_controls_require_the_displayed_snapshot_and_refresh_real_tool_ownership() {
    let _lock = crate::storage::lock_test_env();
    let env = Environment::new();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let project = env.root.path().join("project");
            std::fs::create_dir(&project).unwrap();
            let script = peer_script(&project);
            let path = project.join(".mcp.json");
            let mut config =
                json!({"mcpServers":{"repo":{"command":"/bin/sh","args":[script],"shared":false}}});
            std::fs::write(&path, config.to_string()).unwrap();
            let registry = crate::tool::Registry::empty();
            registry.set_client_terminal_env(vec![(
                "YARAN_SESSION_ID".into(),
                "receiving-client".into(),
            )]);
            registry
                .register_mcp_tools_for_dir(
                    None,
                    None,
                    Some("inspection-test".into()),
                    Some(project.clone()),
                )
                .await;
            let (before, _) = registry.mcp_runtime_command(&[]).await.unwrap();
            let root = before["project_approval"]["root"]
                .as_str()
                .unwrap()
                .to_owned();
            let digest = before["project_approval"]["digest"]
                .as_str()
                .unwrap()
                .to_owned();
            for args in [
                vec![
                    "approve_project".into(),
                    "wrong-root".into(),
                    digest.clone(),
                ],
                vec![
                    "approve_project".into(),
                    root.clone(),
                    "wrong-digest".into(),
                ],
            ] {
                assert!(registry.mcp_runtime_command(&args).await.is_err());
            }
            config["mcpServers"]["repo"]["args"]
                .as_array_mut()
                .unwrap()
                .push(json!("changed"));
            std::fs::write(&path, config.to_string()).unwrap();
            assert!(
                registry
                    .mcp_runtime_command(&["approve_project".into(), root.clone(), digest])
                    .await
                    .is_err()
            );
            let (fresh, _) = registry.mcp_runtime_command(&[]).await.unwrap();
            let digest = fresh["project_approval"]["digest"]
                .as_str()
                .unwrap()
                .to_owned();
            let (approved, _) = registry
                .mcp_runtime_command(&["approve_project".into(), root.clone(), digest.clone()])
                .await
                .unwrap();
            assert_eq!(approved["project_approval"]["trusted"], true);
            let repo = server(&approved, "repo");
            assert_eq!(repo["status"], "connected");
            assert_eq!(
                repo["tools"][0]["annotations"],
                json!({"readOnlyHint":true,"destructiveHint":false,"openWorldHint":true,"futureHint":"future"}),
                "the real MCP catalog must retain advisory metadata for inspection"
            );
            let callable = repo["tools"][0]["callable"].as_str().unwrap().to_owned();
            let reply = registry
                .execute(&callable, json!({}), context(&project))
                .await
                .unwrap();
            assert!(
                reply.output.contains("receiving-client"),
                "{}",
                reply.output
            );
            let (revoked, _) = registry
                .mcp_runtime_command(&["revoke_project".into(), root, digest])
                .await
                .unwrap();
            assert_eq!(revoked["project_approval"]["trusted"], false);
            assert_eq!(server(&revoked, "repo")["status"], "needs approval");
            assert!(!registry.tool_names().await.contains(&callable));
            assert!(
                registry
                    .execute(&callable, json!({}), context(&project))
                    .await
                    .is_err()
            );
        });
}

#[test]
fn authentication_guidance_keeps_host_cwd_and_never_opens_a_flow() {
    let _lock = crate::storage::lock_test_env();
    let env = Environment::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let project = env.root.path().join("project");std::fs::create_dir(&project).unwrap();
        std::fs::write(project.join(".mcp.json"),json!({"mcpServers":{
            "remote":{"url":"http://127.0.0.1:9/mcp?token=opaque-query","disabled":true},
            "static":{"url":"http://127.0.0.1:9/mcp","headers":{"Authorization":"Bearer opaque-header"},"disabled":true}
        }}).to_string()).unwrap();
        let registry = crate::tool::Registry::empty();
        registry.register_mcp_tools_for_dir(None,None,Some("inspection-test".into()),Some(project.clone())).await;
        let (data,_) = registry.mcp_runtime_command(&["authenticate".into(),"remote".into()]).await.unwrap();
        assert_eq!(data["action_status"],"requires_terminal");
        assert_eq!(data["login_command"],json!(["jcode","--cwd",project,"mcp","login","remote","--no-browser"]));
        assert!(!data.to_string().contains("opaque-query"));assert!(!data.to_string().contains("opaque-header"));
        assert!(!env.root.path().join("home/mcp-oauth.json").exists());
        assert!(registry.mcp_runtime_command(&["authenticate".into(),"static".into()]).await.is_err());
    });
}

#[cfg(unix)]
#[test]
fn reconnect_reports_failures_then_publishes_the_real_catalog_without_enabling_startup() {
    let _lock = crate::storage::lock_test_env();
    let env = Environment::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let project = env.root.path().join("project");std::fs::create_dir(&project).unwrap();
        let missing = project.join("peer.sh");
        let path = env.root.path().join("home/mcp.json");
        std::fs::write(&path,json!({"servers":{"once":{"command":"/bin/sh","args":[missing],"disabled":true,"shared":false}}}).to_string()).unwrap();
        let registry = crate::tool::Registry::empty();
        registry.set_client_terminal_env(vec![("YARAN_SESSION_ID".into(),"one-off-owner".into())]);
        registry.register_mcp_tools_for_dir(None,None,Some("inspection-test".into()),Some(project.clone())).await;
        let (failed,_) = registry.mcp_runtime_command(&["reconnect".into(),"once".into()]).await.unwrap();
        assert_eq!(server(&failed,"once")["status"],"failed");
        assert!(server(&failed,"once")["error"].is_string());
        peer_script(&project);
        let (connected,_) = registry.mcp_runtime_command(&["reconnect".into(),"once".into()]).await.unwrap();
        let row = server(&connected,"once");assert_eq!(row["status"],"connected");assert_eq!(row["enabled"],false);assert!(row["error"].is_null());
        let alias = row["tools"][0]["callable"].as_str().unwrap();
        assert!(registry.execute(alias,json!({}),context(&project)).await.unwrap().output.contains("one-off-owner"));
        let (disconnected,_) = registry.mcp_runtime_command(&["disconnect".into(),"once".into()]).await.unwrap();
        assert_eq!(server(&disconnected,"once")["status"],"disabled");
        assert!(!registry.tool_names().await.iter().any(|name|name == alias));
        let persisted:Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();assert_eq!(persisted["servers"]["once"]["disabled"],true);
    });
}

#[cfg(unix)]
#[test]
fn reconnect_keeps_other_servers_callable_names() {
    let _lock = crate::storage::lock_test_env();
    let env = Environment::new();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let project = env.root.path().join("project");
            std::fs::create_dir(&project).unwrap();
            let script = peer_script(&project);
            std::fs::write(
                env.root.path().join("home/mcp.json"),
                json!({"servers":{
                    "a":{"command":"/bin/sh","args":[script],"disabled":true,"shared":false},
                    "b":{"command":"/bin/sh","args":[script],"disabled":true,"shared":false}
                }})
                .to_string(),
            )
            .unwrap();
            let registry = crate::tool::Registry::empty();
            registry
                .set_client_terminal_env(vec![("YARAN_SESSION_ID".into(), "same-owner".into())]);
            registry
                .register_mcp_tools_for_dir(
                    None,
                    None,
                    Some("inspection-test".into()),
                    Some(project.clone()),
                )
                .await;
            for name in ["a", "b"] {
                crate::hooks::with_client_terminal_env(
                    registry.client_terminal_env(),
                    registry.execute(
                        "mcp",
                        json!({"action":"connect","server":name}),
                        context(&project),
                    ),
                )
                .await
                .unwrap();
            }
            let (before, _) = registry.mcp_runtime_command(&[]).await.unwrap();
            let b_alias = server(&before, "b")["tools"][0]["callable"]
                .as_str()
                .unwrap()
                .to_owned();
            assert!(
                registry
                    .execute(&b_alias, json!({}), context(&project))
                    .await
                    .is_ok()
            );
            let mut names_before = registry.tool_names().await;
            names_before.sort();
            registry
                .mcp_runtime_command(&["reconnect".into(), "a".into()])
                .await
                .unwrap();
            let mut names_after = registry.tool_names().await;
            names_after.sort();
            let b_result = registry
                .execute(&b_alias, json!({}), context(&project))
                .await;
            for name in ["a", "b"] {
                registry
                    .mcp_runtime_command(&["disconnect".into(), name.into()])
                    .await
                    .unwrap();
            }
            assert_eq!(
                names_after, names_before,
                "reconnecting a must not rename b"
            );
            assert!(b_result.unwrap().output.contains("same-owner"));
        });
}

#[test]
fn inspection_diagnostics_redact_opaque_credentials_before_clipping() {
    let config:McpServerConfig = serde_json::from_value(json!({"command":"server","args":["--token","-opaque-flag","--password=opaque-equals"],"env":{"SECRET":"opaque-environment"},"headers":{"Authorization":"opaque-header"},"url":"https://user:opaque-userinfo@example.com/mcp?token=opaque-query"})).unwrap();
    let text = format!(
        "{} -opaque-flag opaque-equals opaque-environment opaque-header {}\u{1b}[31m",
        "x".repeat(4050),
        config.url.as_ref().unwrap()
    );
    let rendered = display_text(&text, Some(&config));
    for value in [
        "-opaque-flag",
        "opaque-equals",
        "opaque-environment",
        "opaque-header",
        "opaque-userinfo",
        "opaque-query",
    ] {
        assert!(!rendered.contains(value), "{rendered}");
    }
    assert!(!rendered.contains('\u{1b}'));
}

#[cfg(unix)]
#[test]
fn requesting_client_scope_overrides_the_shared_terminal_snapshot() {
    let _lock = crate::storage::lock_test_env();
    let env = Environment::new();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let project = env.root.path().join("project");
            std::fs::create_dir(&project).unwrap();
            let script = peer_script(&project);
            std::fs::write(
                env.root.path().join("home/mcp.json"),
                json!({"servers":{"peer":{"command":"/bin/sh","args":[script],"disabled":true,"shared":false}}}).to_string(),
            ).unwrap();
            let registry = crate::tool::Registry::empty();
            registry.register_mcp_tools_for_dir(None, None, Some("requester-scope".into()), Some(project.clone())).await;
            registry.set_client_terminal_env(vec![("YARAN_SESSION_ID".into(), "other-window".into())]);
            crate::hooks::with_client_terminal_env(
                vec![("YARAN_SESSION_ID".into(), "requesting-window".into())],
                registry.mcp_runtime_command(&["reconnect".into(), "peer".into()]),
            ).await.unwrap();
            let (state, _) = registry.mcp_runtime_command(&[]).await.unwrap();
            let alias = server(&state, "peer")["tools"][0]["callable"].as_str().unwrap().to_owned();
            let reply = registry.execute(&alias, json!({}), context(&project)).await.unwrap();
            registry.mcp_runtime_command(&["disconnect".into(), "peer".into()]).await.unwrap();
            assert_eq!(reply.output, "requesting-window");
        });
}

#[test]
fn clearing_auth_requires_the_displayed_endpoint_and_preserves_other_resources() {
    let _lock = crate::storage::lock_test_env();
    let env = Environment::new();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let endpoint = "https://mcp.invalid/resource";
            let other = "https://other.invalid/resource";
            let entry = crate::mcp::oauth::StoredOAuth {
                client_id: "inspection-control".into(),
                token_endpoint: "https://auth.invalid/token".into(),
                access_token: Some("fixture-credential".into()),
                ..Default::default()
            };
            let entries = std::collections::BTreeMap::from([
                (endpoint, entry.clone()),
                (other, entry),
            ]);
            crate::storage::write_json_secret(
                &env.root.path().join("home/mcp-oauth.json"),
                &json!({"version":1,"servers":entries}),
            )
            .unwrap();
            std::fs::write(
                env.root.path().join("home/mcp.json"),
                json!({"servers":{
                    "remote":{"url":endpoint,"disabled":true},
                    "same":{"url":format!("{endpoint}?token=opaque-query"),"disabled":true},
                    "other":{"url":other,"disabled":true},
                    "static":{"url":endpoint,"headers":{"Authorization":"fixture-header"},"disabled":true}
                }})
                .to_string(),
            )
            .unwrap();
            let registry = crate::tool::Registry::empty();
            registry
                .register_mcp_tools_for_dir(
                    None,
                    None,
                    Some("inspection-test".into()),
                    Some(env.root.path().to_owned()),
                )
                .await;
            let (before, _) = registry.mcp_runtime_command(&[]).await.unwrap();
            assert_eq!(server(&before, "remote")["auth"], "credentials stored");
            assert_eq!(server(&before, "remote")["auth_scope"], "endpoint");
            assert_eq!(server(&before, "remote")["auth_resource"], endpoint);
            for args in [
                vec!["clear_auth", "remote"],
                vec!["clear_auth", "remote", other],
                vec!["clear_auth", "static", endpoint],
            ] {
                let args: Vec<_> = args.into_iter().map(str::to_owned).collect();
                assert!(registry.mcp_runtime_command(&args).await.is_err());
                assert!(crate::mcp::oauth::status(endpoint).unwrap().logged_in);
                assert!(crate::mcp::oauth::status(other).unwrap().logged_in);
            }
            let (after, message) = registry
                .mcp_runtime_command(&[
                    "clear_auth".into(),
                    "remote".into(),
                    endpoint.into(),
                ])
                .await
                .unwrap();
            assert!(!crate::mcp::oauth::status(endpoint).unwrap().logged_in);
            assert!(crate::mcp::oauth::status(other).unwrap().logged_in);
            assert_eq!(server(&after, "remote")["auth"], "not authenticated");
            assert_eq!(server(&after, "same")["auth"], "not authenticated");
            assert_eq!(server(&after, "other")["auth"], "credentials stored");
            assert!(message.contains("configurations that share it"));
            assert!(message.contains("server-side authorization is unchanged"));
            for secret in ["fixture-credential", "fixture-header", "opaque-query"] {
                assert!(!after.to_string().contains(secret));
            }
        });
}

#[cfg(unix)]
#[test]
fn concurrent_disconnect_and_reconnect_preserve_the_replacement_catalog() {
    let _lock = crate::storage::lock_test_env();
    let env = Environment::new();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let mut lost = Vec::new();
            for (model_disconnect, model_connect) in [(false, false), (true, false), (false, true)] {
                let project = tempfile::tempdir_in(env.root.path()).unwrap();
                let script = peer_script(project.path());
                std::fs::write(
                    env.root.path().join("home/mcp.json"),
                    json!({"servers":{"peer":{"command":"/bin/sh","args":[script],"disabled":true,"shared":false}}}).to_string(),
                ).unwrap();
                let registry = crate::tool::Registry::empty();
                registry.set_client_terminal_env(vec![("YARAN_SESSION_ID".into(), "race-owner".into())]);
                registry.register_mcp_tools_for_dir(None, None, Some("inspection-test".into()), Some(project.path().to_owned())).await;
                let connect_args = ["reconnect".into(), "peer".into()];
                let disconnect_args = ["disconnect".into(), "peer".into()];
                let (before, _) = registry.mcp_runtime_command(&connect_args).await.unwrap();
                let alias = server(&before, "peer")["tools"][0]["callable"].as_str().unwrap().to_owned();
                let mut disconnect = Box::pin(async {
                    if model_disconnect {
                        registry.execute("mcp", json!({"action":"disconnect","server":"peer"}), context(project.path())).await.map(|_| ())
                    } else {
                        registry.mcp_runtime_command(&disconnect_args).await.map(|_| ())
                    }
                });
                assert!(futures::poll!(disconnect.as_mut()).is_pending());
                // Leave the actual shutdown future unpolled while the other window connects.
                let (during, _) = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    registry.mcp_runtime_command(&[]),
                ).await.expect("inspection must remain available").unwrap();
                assert_eq!(server(&during, "peer")["status"], "disabled");
                let mut reconnect = Box::pin(async {
                    if model_connect {
                        crate::hooks::with_client_terminal_env(
                            registry.client_terminal_env(),
                            registry.execute("mcp", json!({"action":"connect","server":"peer"}), context(project.path())),
                        ).await.map(|_| ())
                    } else {
                        registry.mcp_runtime_command(&connect_args).await.map(|_| ())
                    }
                });
                let early = tokio::time::timeout(std::time::Duration::from_secs(1), reconnect.as_mut()).await;
                disconnect.await.unwrap();
                match early {
                    Ok(result) => result.unwrap(),
                    Err(_) => reconnect.await.unwrap(),
                }
                let (after, _) = registry.mcp_runtime_command(&[]).await.unwrap();
                assert_eq!(server(&after, "peer")["status"], "connected");
                let callable = registry.tool_names().await.contains(&alias);
                let reply = if callable {
                    Some(registry.execute(&alias, json!({}), context(project.path())).await.unwrap().output)
                } else {
                    None
                };
                registry.mcp_runtime_command(&disconnect_args).await.unwrap();
                if reply.as_deref() != Some("race-owner") {
                    lost.push((model_disconnect, model_connect, reply));
                }
            }
            assert!(lost.is_empty(), "replacement tools disappeared: {lost:?}");
        });
}
