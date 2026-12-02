use super::*;
use std::ffi::OsString;
use std::path::Path;

#[cfg(unix)]
#[tokio::test]
async fn acp_new_and_resumed_sessions_advertise_server_failover() {
    for resume in [false, true] {
        let (client, server) = tokio::net::UnixStream::pair().unwrap();
        let (reader, writer) = client.into_split();
        let daemon = tokio::spawn(async move {
            let (reader, mut writer) = server.into_split();
            let mut reader = BufReader::new(reader);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let request: Request = serde_json::from_str(&line).unwrap();
            let Request::Subscribe {
                id,
                supports_server_failover,
                target_session_id,
                mcp_servers,
                ..
            } = request
            else {
                panic!("expected ACP subscription");
            };
            assert!(
                supports_server_failover,
                "ACP must delegate account failover to the daemon"
            );
            assert_eq!(target_session_id.as_deref(), resume.then_some("existing"));
            // session/new and session/load both hand the session's MCP servers
            // to the daemon session.
            assert_eq!(mcp_servers["t3-code"]["command"], "node");
            assert_eq!(
                mcp_servers["t3-code"]["env"]["T3_ACP_MCP_ENDPOINT"],
                "http://x"
            );
            // Stop after the subscription, without needing a live provider or daemon.
            let response = json!({"type": "error", "id": id, "message": "subscription captured"});
            writer
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
        });
        let runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);
        let cwd = PathBuf::from("/acp-test");
        let mcp_servers = acp_mcp_servers(&json!({"mcpServers": [{
            "name": "t3-code",
            "command": "node",
            "args": ["acp-mcp-bridge"],
            "env": [{"name": "T3_ACP_MCP_ENDPOINT", "value": "http://x"}],
        }]}))
        .unwrap();
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            if resume {
                runtime
                    .attach_existing_session_connected(
                        "existing".into(),
                        cwd,
                        false,
                        mcp_servers,
                        reader,
                        writer,
                    )
                    .await
            } else {
                runtime
                    .create_new_session_connected(cwd, mcp_servers, reader, writer)
                    .await
            }
        })
        .await
        .expect("ACP subscription timed out");
        daemon.await.unwrap();
        assert_eq!(
            result
                .err()
                .expect("mock daemon rejects subscription")
                .to_string(),
            "subscription captured"
        );
    }
}

struct AcpTestHome {
    _directory: tempfile::TempDir,
    previous_home: Option<OsString>,
    previous_runtime_dir: Option<OsString>,
}

impl AcpTestHome {
    fn new() -> Self {
        let directory = tempfile::tempdir().expect("ACP test home");
        let previous_home = std::env::var_os("JCODE_HOME");
        let previous_runtime_dir = std::env::var_os("JCODE_RUNTIME_DIR");
        crate::env::set_var("JCODE_HOME", directory.path());
        crate::env::set_var("JCODE_RUNTIME_DIR", directory.path().join("runtime"));
        Self {
            _directory: directory,
            previous_home,
            previous_runtime_dir,
        }
    }
}

impl Drop for AcpTestHome {
    fn drop(&mut self) {
        if let Some(previous) = &self.previous_home {
            crate::env::set_var("JCODE_HOME", previous);
        } else {
            crate::env::remove_var("JCODE_HOME");
        }
        if let Some(previous) = &self.previous_runtime_dir {
            crate::env::set_var("JCODE_RUNTIME_DIR", previous);
        } else {
            crate::env::remove_var("JCODE_RUNTIME_DIR");
        }
    }
}

const FAKE_FORK_CHILD: &str = "session_fake_fork_child";

/// A daemon that serves each connection concurrently: a catalog request gets an
/// empty catalog, `split` the fixed child id, tool approval an old-daemon
/// rejection, and anything else `done`. The first `message` is reported.
#[cfg(unix)]
fn spawn_fake_acp_daemon(
    listener: tokio::net::UnixListener,
) -> tokio::sync::oneshot::Receiver<Value> {
    let (prompt_tx, prompt_rx) = tokio::sync::oneshot::channel::<Value>();
    let prompt_tx = Arc::new(std::sync::Mutex::new(Some(prompt_tx)));
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let prompt_tx = Arc::clone(&prompt_tx);
            tokio::spawn(async move {
                let (reader, mut writer) = stream.into_split();
                let mut reader = BufReader::new(reader);
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                        break;
                    }
                    let Ok(request) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    if request["type"] == "message"
                        && let Some(tx) = prompt_tx.lock().unwrap().take()
                    {
                        let _ = tx.send(request.clone());
                    }
                    let Some(id) = request.get("id") else {
                        continue;
                    };
                    let response = match request["type"].as_str() {
                        Some("get_model_catalog") => json!({
                            "type": "history",
                            "id": id,
                            "session_id": "fake",
                            "messages": [],
                        }),
                        Some("split") => json!({
                            "type": "split_response",
                            "id": id,
                            "new_session_id": FAKE_FORK_CHILD,
                            "new_session_name": "child",
                        }),
                        Some("set_tool_approval") => {
                            json!({"type": "error", "id": 0, "message": "unsupported"})
                        }
                        _ => json!({"type": "done", "id": id}),
                    };
                    if writer
                        .write_all(format!("{response}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            });
        }
    });
    prompt_rx
}

#[cfg(unix)]
#[tokio::test]
async fn forked_session_accepts_a_prompt_on_the_requesting_connection() {
    let _guard = crate::storage::lock_test_env();
    let _home = AcpTestHome::new();
    let mut parent = crate::session::Session::create(None, None);
    parent.save_prepared().expect("save parent session");
    let parent_id = parent.id.clone();
    assert!(
        crate::session::session_exists(&parent_id),
        "parent session must be visible before forking"
    );

    let socket = crate::server::socket_path();
    std::fs::create_dir_all(socket.parent().expect("socket parent")).expect("runtime dir");
    let listener = tokio::net::UnixListener::bind(&socket).expect("bind fake daemon");
    let prompt_rx = spawn_fake_acp_daemon(listener);

    let runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);
    runtime
        .handle_session_fork(JsonRpcMessage {
            id: Some(json!(1)),
            method: Some("session/fork".into()),
            params: json!({"sessionId": parent_id}),
        })
        .await
        .expect("fork should attach");

    let child_id = {
        let sessions = runtime.sessions.lock().await;
        assert_eq!(sessions.len(), 1, "fork should register one session");
        sessions.keys().next().expect("forked session").clone()
    };
    assert_ne!(child_id, parent_id);
    assert_eq!(child_id, FAKE_FORK_CHILD);

    runtime
        .handle_session_prompt(JsonRpcMessage {
            id: Some(json!(2)),
            method: Some("session/prompt".into()),
            params: json!({
                "sessionId": child_id,
                "prompt": [{"type": "text", "text": "continue in the fork"}]
            }),
        })
        .await
        .expect("prompt should be accepted");

    let prompt = tokio::time::timeout(std::time::Duration::from_secs(2), prompt_rx)
        .await
        .expect("prompt should reach the forked connection")
        .expect("fake daemon should observe the prompt");
    assert_eq!(prompt["content"], "continue in the fork");
}

#[test]
fn acp_tool_kind_maps_core_tools() {
    assert_eq!(tool_kind("read"), "read");
    assert_eq!(tool_kind("apply_patch"), "edit");
    assert_eq!(tool_kind("bash"), "execute");
    assert_eq!(tool_kind("agentgrep"), "search");
    assert_eq!(tool_kind("webfetch"), "fetch");
    assert_eq!(tool_kind("swarm"), "other");
    // Tools ACP clients gained with the full profile should not all render
    // as generic "other" cards.
    assert_eq!(tool_kind("bg"), "execute");
    assert_eq!(tool_kind("codemode"), "execute");
    assert_eq!(tool_kind("skill_manage"), "read");
    assert_eq!(tool_kind("todo"), "think");
    assert_eq!(tool_kind("websearch"), "fetch");
}

#[test]
fn json_rpc_parse_errors_use_standard_codes() {
    let (code, _) = JsonRpcMessage::parse("not json").unwrap_err();
    assert_eq!(code, JSONRPC_PARSE_ERROR);

    let (code, message) = JsonRpcMessage::parse(r#"{"method":"initialize"}"#).unwrap_err();
    assert_eq!(code, JSONRPC_INVALID_REQUEST);
    assert!(message.contains("jsonrpc"));
}

#[test]
fn prompt_from_params_accepts_text_images_and_resources() {
    let params = json!({
        "sessionId": "s1",
        "prompt": [
            {"type": "text", "text": "hello"},
            {"type": "image", "mimeType": "image/png", "data": "abc"},
            {"type": "resource", "resource": {"uri": "file:///tmp/a.rs", "text": "fn main(){}"}},
            {"type": "resource_link", "uri": "file:///tmp/b.rs", "name": "b.rs"}
        ]
    });
    let (text, images) = prompt_from_params(&params).unwrap();
    assert!(text.contains("hello"));
    assert!(text.contains("Embedded resource: file:///tmp/a.rs"));
    assert!(text.contains("Resource link: b.rs"));
    assert_eq!(images, vec![("image/png".to_string(), "abc".to_string())]);
}

#[test]
fn prompt_usage_deduplicates_live_snapshots_and_resets_per_call() {
    let mut usage = TurnUsage::default();
    usage.observe_snapshot(10, 2, Some(4), None);
    usage.observe_snapshot(10, 3, Some(4), Some(5));
    usage.observe_snapshot(10, 3, Some(4), Some(5));
    // Stale or partial snapshots must not lower the per-call watermark.
    usage.observe_snapshot(8, 1, Some(2), None);
    usage.observe_snapshot(10, 3, Some(4), Some(5));
    assert_eq!(usage.input_tokens, 10);
    assert_eq!(usage.output_tokens, 3);
    assert_eq!(usage.cached_read_tokens, Some(4));
    assert_eq!(usage.cached_write_tokens, Some(5));
    usage.begin_call();
    usage.observe_snapshot(20, 3, Some(6), Some(7));
    assert_eq!(usage.input_tokens, 30);
    assert_eq!(usage.output_tokens, 6);
    assert_eq!(usage.cached_read_tokens, Some(10));
    assert_eq!(usage.cached_write_tokens, Some(12));
}

#[test]
fn prompt_response_reports_usage_accumulated_across_the_turn() {
    let mut usage = TurnUsage::default();
    usage.add(10, 2, Some(4), Some(5));
    usage.add(20, 3, Some(6), Some(7));

    assert_eq!(
        prompt_response("end_turn", &usage),
        json!({
            "stopReason": "end_turn",
            "usage": {
                "totalTokens": 57,
                "inputTokens": 30,
                "outputTokens": 5,
                "cachedReadTokens": 10,
                "cachedWriteTokens": 12,
            }
        })
    );
}

#[test]
fn prompt_response_omits_unreported_usage_and_cache_fields() {
    assert_eq!(
        prompt_response("end_turn", &TurnUsage::default()),
        json!({ "stopReason": "end_turn" })
    );

    let mut usage = TurnUsage::default();
    usage.add(10, 2, None, None);
    assert_eq!(
        prompt_response("cancelled", &usage),
        json!({
            "stopReason": "cancelled",
            "usage": {
                "totalTokens": 12,
                "inputTokens": 10,
                "outputTokens": 2,
            }
        })
    );
}

#[test]
fn initialize_standard_announces_only_opt_in_extensions() {
    let result = initialize_result(&json!({"protocolVersion": 1}), AcpProfile::Standard);
    assert_eq!(result["protocolVersion"], 1);
    let jcode = &result["agentCapabilities"]["_meta"]["jcode"];
    assert_eq!(
        jcode["extensions"],
        json!(["steer", "subagents", "background_tasks", "usage"])
    );
    assert_eq!(result["agentCapabilities"]["loadSession"], true);
}

#[test]
fn initialize_advertises_session_fork() {
    let result = initialize_result(&json!({"protocolVersion": 1}), AcpProfile::Standard);
    assert!(
        result["agentCapabilities"]["sessionCapabilities"]["fork"].is_object(),
        "ACP clients fork a chat only when the capability is advertised"
    );
}

#[test]
fn fork_cwd_is_optional_but_must_be_absolute() {
    assert_eq!(optional_absolute_cwd(&json!({})).unwrap(), None);
    assert_eq!(optional_absolute_cwd(&json!({"cwd": "  "})).unwrap(), None);
    assert_eq!(
        optional_absolute_cwd(&json!({"cwd": "/work/tree"})).unwrap(),
        Some(PathBuf::from("/work/tree"))
    );
    assert!(
        optional_absolute_cwd(&json!({"cwd": "work/tree"}))
            .unwrap_err()
            .contains("must be absolute")
    );
}

#[test]
fn fork_rejects_unsupported_options_instead_of_ignoring_them() {
    assert!(validate_session_fork_params(&json!({"sessionId": "s"})).is_ok());
    assert!(
        validate_session_fork_params(
            &json!({"sessionId": "s", "cursorId": null, "mcpServers": []})
        )
        .is_ok()
    );
    assert!(
        validate_session_fork_params(&json!({"sessionId": "s", "cursorId": "cur_1"}))
            .unwrap_err()
            .contains("cursors")
    );
    // The fork runs the copy's mcpServers; their shape is checked by acp_mcp_servers.
    assert!(
        validate_session_fork_params(
            &json!({"sessionId": "s", "mcpServers": [{"name": "server"}]})
        )
        .is_ok()
    );
    assert!(
        acp_mcp_servers(&json!({"sessionId": "s", "mcpServers": "server"}))
            .unwrap_err()
            .contains("must be an array")
    );
}

#[test]
fn initialize_full_advertises_jcode_extension_meta() {
    let result = initialize_result(&json!({"protocolVersion": 1}), AcpProfile::Full);
    assert_eq!(
        result["agentCapabilities"]["_meta"]["jcode"]["profile"],
        "full"
    );
}

#[test]
fn event_mapper_maps_tool_lifecycle() {
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard);
    let start = mapper.map_event(ServerEvent::ToolStart {
        id: "tool1".to_string(),
        name: "bash".to_string(),
    });
    assert_eq!(start[0]["sessionUpdate"], "tool_call");
    assert_eq!(start[0]["kind"], "execute");

    let input = mapper.map_event(ServerEvent::ToolInput {
        id: None,
        delta: "{\"command\":\"true\"}".to_string(),
    });
    assert_eq!(input[0]["rawInput"]["command"], "true");

    let done = mapper.map_event(ServerEvent::ToolDone {
        id: "tool1".to_string(),
        name: "bash".to_string(),
        output: "ok".to_string(),
        error: None,
    });
    assert_eq!(done[0]["status"], "completed");
    assert_eq!(done[0]["content"][0]["content"]["text"], "ok");
}

#[test]
fn event_mapper_keeps_overlapping_tool_inputs_on_their_call() {
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard);
    for id in ["a", "b"] {
        mapper.map_event(ServerEvent::ToolStart {
            id: id.to_string(),
            name: "bash".to_string(),
        });
        assert!(
            mapper
                .map_event(ServerEvent::ToolInput {
                    id: Some(id.to_string()),
                    delta: "{\"command\":".to_string(),
                })
                .is_empty()
        );
    }
    for (id, command) in [("a", "true"), ("b", "false")] {
        let updates = mapper.map_event(ServerEvent::ToolInput {
            id: Some(id.to_string()),
            delta: format!("\"{command}\"}}"),
        });
        assert_eq!(
            updates,
            vec![json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": id,
                "rawInput": {"command": command},
            })]
        );
    }
    for (id, command) in [("a", "true"), ("b", "false")] {
        let updates = mapper.map_event(ServerEvent::ToolExec {
            id: id.to_string(),
            name: "bash".to_string(),
        });
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0]["toolCallId"], id);
        assert_eq!(updates[0]["status"], "in_progress");
        assert_eq!(updates[0]["rawInput"], json!({"command": command}));
    }
}

#[test]
fn event_mapper_suppresses_incomplete_legacy_tool_input() {
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard);
    assert!(
        mapper
            .map_event(ServerEvent::ToolInput {
                id: None,
                delta: "ignored without a tool".to_string(),
            })
            .is_empty()
    );
    mapper.map_event(ServerEvent::ToolStart {
        id: "legacy".to_string(),
        name: "bash".to_string(),
    });
    for delta in ["", "{", "\"command\":"] {
        assert!(
            mapper
                .map_event(ServerEvent::ToolInput {
                    id: None,
                    delta: delta.to_string(),
                })
                .is_empty()
        );
    }
    let updates = mapper.map_event(ServerEvent::ToolInput {
        id: None,
        delta: "\"true\"}".to_string(),
    });
    assert_eq!(
        updates,
        vec![json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "legacy",
            "rawInput": {"command": "true"},
        })]
    );
}

#[test]
fn acp_mcp_servers_become_claude_code_entries() {
    // T3 Code's stdio bridge entry shape.
    let servers = acp_mcp_servers(&json!({"mcpServers": [
        {
            "name": "t3-code",
            "command": "/Applications/T3 Code.app/Contents/MacOS/T3 Code",
            "args": ["/x/main.js", "acp-mcp-bridge"],
            "env": [
                {"name": "ELECTRON_RUN_AS_NODE", "value": "1"},
                {"name": "T3_ACP_MCP_AUTHORIZATION", "value": "Bearer secret"},
            ],
        },
        {
            "type": "http",
            "name": "web",
            "url": "https://example.test/mcp",
            "headers": [{"name": "Authorization", "value": "Bearer h"}],
        },
    ]}))
    .unwrap();
    assert_eq!(
        servers["t3-code"],
        json!({
            "type": "stdio",
            "command": "/Applications/T3 Code.app/Contents/MacOS/T3 Code",
            "args": ["/x/main.js", "acp-mcp-bridge"],
            "env": {"ELECTRON_RUN_AS_NODE": "1", "T3_ACP_MCP_AUTHORIZATION": "Bearer secret"},
        })
    );
    assert_eq!(
        servers["web"],
        json!({"type": "http", "url": "https://example.test/mcp", "headers": {"Authorization": "Bearer h"}})
    );
    assert!(
        acp_mcp_servers(&json!({"mcpServers": []}))
            .unwrap()
            .is_empty()
    );
    assert!(acp_mcp_servers(&json!({})).unwrap().is_empty());
}

#[test]
fn malformed_acp_mcp_servers_are_rejected_with_their_index() {
    for (servers, needle) in [
        (json!({"name": "fs"}), "command"),
        (json!({"command": "x"}), "name"),
        (json!({"name": "fs", "command": "x", "args": [1]}), "args"),
        (
            json!({"name": "fs", "command": "x", "env": [{"name": "A"}]}),
            "env",
        ),
        (
            json!({"type": "sse", "name": "s", "url": "http://x"}),
            "sse",
        ),
        (
            json!({"type": "http", "name": "h", "url": "file:///x"}),
            "url",
        ),
        (json!("fs"), "object"),
    ] {
        let err = acp_mcp_servers(&json!({"mcpServers": [servers]})).unwrap_err();
        assert!(err.starts_with("ACP mcpServers[0]:"), "{err}");
        assert!(err.contains(needle), "{err}");
    }
    let duplicate = json!({"mcpServers": [
        {"name": "a", "command": "x"},
        {"name": "a", "command": "y"},
    ]});
    assert!(
        acp_mcp_servers(&duplicate)
            .unwrap_err()
            .contains("duplicate")
    );
    assert!(acp_mcp_servers(&json!({"mcpServers": {}})).is_err());
}

#[test]
fn only_host_tool_env_is_forwarded() {
    assert!(is_host_tool_env_key("T3CODE_THREAD_ID"));
    assert!(is_host_tool_env_key("T3_ACP_MCP_ENTRYPOINT"));
    assert!(!is_host_tool_env_key("HOME"));
    assert!(!is_host_tool_env_key("T3"));
    assert!(!is_host_tool_env_key("OPENAI_API_KEY"));
}

#[test]
fn initialize_advertises_only_working_mcp_transports() {
    let result = initialize_result(&json!({}), AcpProfile::Standard);
    let mcp = &result["agentCapabilities"]["mcpCapabilities"];
    assert_eq!(mcp["http"], true);
    assert_eq!(mcp["sse"], false);
}

#[test]
fn advertised_commands_cover_all_acp_daemon_model_controls() {
    let commands = acp_available_commands();
    let names: Vec<&str> = commands
        .iter()
        .map(|command| command["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["model", "models", "effort"]);
    assert_eq!(commands[0]["input"]["hint"], "model id (optional)");
    assert!(commands[1].get("input").is_none());
    assert!(
        commands[2]["input"]["hint"]
            .as_str()
            .unwrap()
            .contains("high")
    );
}

#[test]
fn advertised_commands_parse_to_real_dispatch_variants() {
    assert_eq!(
        parse_acp_slash_command("/model claude-sonnet-4-5")
            .unwrap()
            .unwrap(),
        AcpSlashCommand::Model(Some("claude-sonnet-4-5".to_string()))
    );
    assert_eq!(
        parse_acp_slash_command("/model ").unwrap().unwrap(),
        AcpSlashCommand::Model(None)
    );
    assert_eq!(
        parse_acp_slash_command("/models").unwrap().unwrap(),
        AcpSlashCommand::Models
    );
    assert_eq!(
        parse_acp_slash_command("/effort xhigh").unwrap().unwrap(),
        AcpSlashCommand::Effort(Some("xhigh".to_string()))
    );
    assert!(parse_acp_slash_command("/models now").unwrap().is_err());
    assert!(parse_acp_slash_command("/not-advertised").is_none());
    assert!(parse_acp_slash_command(" /model literal").is_none());
    assert!(parse_acp_slash_command("ordinary prompt").is_none());
}

fn project_skills(names: &[&str]) -> (tempfile::TempDir, crate::skill::SkillRegistry) {
    let dir = tempfile::tempdir().unwrap();
    for name in names {
        let skill_dir = dir.path().join(".jcode/skills").join(name);
        std::fs::create_dir_all(&skill_dir).unwrap();
        std::fs::write(
            skill_dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Test {name}\n---\nDo {name}.\n"),
        )
        .unwrap();
    }
    let registry = crate::skill::SkillRegistry::load_project_overlay(Some(dir.path())).unwrap();
    (dir, registry)
}

#[test]
fn slash_and_dollar_skill_invocations_resolve_with_trailing_prompt() {
    let (_dir, skills) = project_skills(&["interrogate"]);
    assert_eq!(
        resolve_acp_skill_invocation(&skills, "/interrogate"),
        Some(("interrogate".to_string(), None))
    );
    assert_eq!(
        resolve_acp_skill_invocation(&skills, "/interrogate the auth flow\n"),
        Some(("interrogate".to_string(), Some("the auth flow".to_string())))
    );
    assert_eq!(
        resolve_acp_skill_invocation(&skills, "$interrogate why"),
        Some(("interrogate".to_string(), Some("why".to_string())))
    );
}

#[test]
fn unknown_escaped_and_path_like_slash_text_is_untouched() {
    let (_dir, skills) = project_skills(&["interrogate"]);
    for text in [
        "/unknown do things",
        "/home/user/file.rs explain",
        " /interrogate escaped",
        "please /interrogate",
        "$HOME is set",
        "ordinary prompt",
    ] {
        assert_eq!(resolve_acp_skill_invocation(&skills, text), None, "{text}");
    }
}

#[test]
fn explicit_skill_metadata_is_read_from_prompt_meta() {
    assert_eq!(
        explicit_skill_from_params(&json!({"_meta": {"jcode": {"skill": "/interrogate"}}})),
        Some("interrogate".to_string())
    );
    assert_eq!(
        explicit_skill_from_params(&json!({"_meta": {"activeSkill": "$review"}})),
        Some("review".to_string())
    );
    assert_eq!(
        explicit_skill_from_params(&json!({"_meta": {"skill": " "}})),
        None
    );
    assert_eq!(explicit_skill_from_params(&json!({})), None);
}

#[test]
fn skill_commands_advertise_installed_skills_without_shadowing_builtins() {
    let (_dir, skills) = project_skills(&["interrogate", "model"]);
    let commands = acp_skill_commands(&skills);
    let names: Vec<&str> = commands
        .iter()
        .map(|command| command["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["$interrogate"]);
    assert_eq!(commands[0]["description"], "Test interrogate");
}

#[test]
fn compatibility_methods_accept_host_field_names_and_aliases() {
    assert_eq!(
        compatibility_option_value(
            &json!({"modelId": "deepseek-v4-flash"}),
            &["modelId", "model"],
            "session/set_model"
        )
        .unwrap(),
        "deepseek-v4-flash"
    );
    assert_eq!(
        compatibility_option_value(
            &json!({"reasoningEffort": "high"}),
            &["effort", "reasoningEffort"],
            "session/set_reasoning_effort"
        )
        .unwrap(),
        "high"
    );
    assert!(
        compatibility_option_value(
            &json!({"effort": ""}),
            &["effort", "reasoningEffort"],
            "session/set_reasoning_effort"
        )
        .unwrap_err()
        .contains("non-empty")
    );
}

#[test]
fn cwd_must_be_absolute() {
    let params = json!({"cwd": "relative"});
    assert!(cwd_from_params(&params).is_err());
    let params = json!({"cwd": "/tmp"});
    assert_eq!(cwd_from_params(&params).unwrap(), Path::new("/tmp"));
}

#[test]
fn config_options_include_model_selector_and_effort_ladder() {
    let state = SessionUiState {
        provider_name: Some("openai".to_string()),
        model: Some("gpt-5.2".to_string()),
        available_models: vec!["gpt-5.2".to_string(), "gpt-5.2-codex".to_string()],
        reasoning_effort: Some("high".to_string()),
        ..Default::default()
    };
    let options = session_config_options(&state);
    assert_eq!(options.len(), 2);

    let model = &options[0];
    assert_eq!(model["id"], CONFIG_ID_MODEL);
    assert_eq!(model["category"], "model");
    assert_eq!(model["type"], "select");
    assert_eq!(model["currentValue"], "gpt-5.2");
    assert_eq!(model["options"].as_array().unwrap().len(), 2);

    let effort = &options[1];
    assert_eq!(effort["id"], CONFIG_ID_EFFORT);
    assert_eq!(effort["category"], "thought_level");
    assert_eq!(effort["currentValue"], "high");
    let effort_values: Vec<&str> = effort["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|option| option["value"].as_str().unwrap())
        .collect();
    assert!(effort_values.contains(&"medium"));
    assert!(
        !effort_values.iter().any(|value| value.starts_with("swarm")),
        "swarm sentinels are TUI-only and must not leak over ACP: {effort_values:?}"
    );
}

#[test]
fn route_catalog_distinguishes_duplicate_models_by_provider() {
    let routes = ["OpenAI", "Other Gateway"].map(|provider| {
        serde_json::from_value::<crate::provider::ModelRoute>(json!({
            "model": "shared-model", "provider": provider,
            "api_method": "openai-compatible", "available": true, "detail": ""
        }))
        .unwrap()
    });
    let state = SessionUiState {
        provider_name: Some("OpenAI".into()),
        model: Some("shared-model".into()),
        available_models: vec!["shared-model".into()],
        available_model_routes: routes.to_vec(),
        ..Default::default()
    };
    let models = session_models(&state).unwrap();
    let choices = models["availableModels"].as_array().unwrap();
    assert_eq!(choices.len(), 2);
    assert_ne!(choices[0]["modelId"], choices[1]["modelId"]);
    assert!(choices[0]["name"].as_str().unwrap().contains("OpenAI"));
    assert!(
        choices[1]["name"]
            .as_str()
            .unwrap()
            .contains("Other Gateway")
    );
    assert_eq!(models["currentModelId"], choices[0]["modelId"]);
    assert_eq!(
        session_config_options(&state)[0]["currentValue"],
        models["currentModelId"]
    );
    for (choice, route) in choices.iter().zip(&routes) {
        let id = choice["modelId"].as_str().unwrap();
        assert!(id.len() <= 128);
        let Request::SetRoute {
            id: request_id,
            selection,
            automatic_failover,
        } = state.model_request(42, id).unwrap()
        else {
            panic!("expected exact route")
        };
        assert_eq!(request_id, 42);
        assert!(!automatic_failover);
        assert_eq!(
            selection,
            crate::provider::RouteSelection::from_model_route(route)
        );
    }
    let mut refreshed = state.clone();
    refreshed.available_model_routes.reverse();
    refreshed.available_model_routes[0].detail = "updated quota".into();
    assert_eq!(
        session_models(&refreshed).unwrap()["availableModels"][0]["modelId"],
        choices[1]["modelId"]
    );
    assert!(state.model_request(1, "jcode-route:unknown").is_err());
    assert!(
        matches!(state.model_request(1, "legacy-model").unwrap(), Request::SetModel { model, .. } if model == "legacy-model")
    );
}

#[tokio::test]
async fn route_switch_preserves_selection_on_daemon_failure() {
    let routes: Vec<crate::provider::ModelRoute> = ["first", "second"]
        .map(|provider| {
            serde_json::from_value(json!({ "model": "shared", "provider": provider,
            "api_method": "openai-compatible", "available": true, "detail": "" }))
            .unwrap()
        })
        .to_vec();
    let initial = SessionUiState::from_history_fields(
        Some("first".into()),
        Some("shared".into()),
        vec!["shared".into()],
        routes.clone(),
        None,
    );
    let choices = initial.model_choices();
    let target = choices[1].0.clone();
    let (client, server) = crate::transport::stream_pair().unwrap();
    let (reader, writer) = client.into_split();
    let session = DaemonSession::new("test".into(), reader, writer, 1).with_ui_state(initial);
    let expected = crate::provider::RouteSelection::from_model_route(&routes[1]);
    let daemon = tokio::spawn(async move {
        let (reader, mut writer) = server.into_split();
        let mut reader = BufReader::new(reader);
        for (id, error) in [
            (1, None),
            (2, Some("route unavailable")),
            (3, Some("rejected")),
        ] {
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let request: Request = serde_json::from_str(&line).unwrap();
            assert!(
                matches!(request, Request::SetRoute { selection, automatic_failover: false, .. } if selection == expected)
            );
            let event = if id == 3 {
                json!({"type": "error", "id": id, "message": error.unwrap()})
            } else {
                json!({"type": "model_changed", "id": id, "model": "shared",
                    "provider_name": "second", "error": error, "reasoning_effort": null})
            };
            writer
                .write_all(format!("{event}\n").as_bytes())
                .await
                .unwrap();
        }
    });
    set_session_model(&session, 1, &target).await.unwrap();
    let selected = session_config_options(&*session.ui_state.lock().await);
    assert_eq!(selected[0]["currentValue"], target);
    assert!(set_session_model(&session, 2, &target).await.is_err());
    assert_eq!(
        session_config_options(&*session.ui_state.lock().await),
        selected
    );
    assert!(set_session_model(&session, 3, &target).await.is_err());
    assert_eq!(
        session_config_options(&*session.ui_state.lock().await),
        selected
    );
    daemon.await.unwrap();
}

#[test]
fn route_catalog_restore_and_push_do_not_guess_ambiguous_runtime() {
    let routes: Vec<crate::provider::ModelRoute> = ["openai-oauth", "openai-api"]
        .map(|method| {
            serde_json::from_value(json!({ "model": "shared", "provider": "OpenAI",
            "api_method": method, "available": true, "detail": "" }))
            .unwrap()
        })
        .to_vec();
    let mut state = SessionUiState::from_history_fields(
        Some("OpenAI".into()),
        Some("shared".into()),
        vec!["shared".into()],
        routes.clone(),
        None,
    );
    let choices = state.model_choices();
    assert_eq!(state.current_model_id().as_deref(), Some("shared"));
    assert_eq!(choices.len(), 3);
    assert_ne!(choices[1].0, choices[2].0);
    let pinned = crate::provider::RouteSelection::from_model_route(&routes[1]);
    state.model = Some(pinned.routed_model_spec());
    let pinned_id = state.current_model_id().unwrap();
    assert_eq!(pinned_id, choices[2].0);
    state.selected_route = Some(pinned);
    let mut unavailable = routes.clone();
    unavailable[0].available = false;
    let event = ServerEvent::AvailableModelsUpdated {
        provider_name: None,
        provider_model: None,
        available_models: vec!["shared".into()],
        available_model_routes: unavailable,
    };
    assert!(state.apply_model_event(&event));
    assert_eq!(state.current_model_id().unwrap(), pinned_id);
    assert_eq!(state.model_choices().len(), 1);
    assert!(state.model_request(1, &choices[1].0).is_err());
    let changed: ServerEvent = serde_json::from_value(json!({
        "type": "model_changed", "id": 99, "model": "shared", "provider_name": "OpenAI",
        "reasoning_effort": null
    }))
    .unwrap();
    assert!(state.apply_model_event(&changed));
    assert!(state.selected_route.is_none());
    assert_eq!(state.current_model_id().as_deref(), Some("shared"));
    apply_model_catalog(
        &mut state,
        Some("OpenAI".into()),
        Some("shared".into()),
        vec!["shared".into()],
        vec![routes[1].clone()],
        None,
    );
    assert_eq!(state.current_model_id().unwrap(), pinned_id);
    // A names-only catalog is an oversized broadcast with its routes stripped.
    apply_model_catalog(
        &mut state,
        None,
        None,
        vec!["shared".into()],
        Vec::new(),
        None,
    );
    assert_eq!(state.current_model_id().unwrap(), pinned_id);
    assert!(state.model_choices().iter().any(|(id, _)| id == &pinned_id));
    apply_model_catalog(
        &mut state,
        Some("Anthropic".into()),
        None,
        vec!["shared".into()],
        Vec::new(),
        None,
    );
    assert_eq!(state.current_model_id().as_deref(), Some("shared"));
    assert!(matches!(
        state.model_request(1, "shared").unwrap(),
        Request::SetModel { .. }
    ));
}

#[test]
fn config_options_current_model_prepended_when_not_listed() {
    let state = SessionUiState {
        provider_name: Some("anthropic".to_string()),
        model: Some("claude-opus-4-6".to_string()),
        available_models: vec!["claude-sonnet-4-5".to_string()],
        reasoning_effort: None,
        ..Default::default()
    };
    let options = session_config_options(&state);
    let model_values: Vec<&str> = options[0]["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|option| option["value"].as_str().unwrap())
        .collect();
    assert_eq!(model_values[0], "claude-opus-4-6");
    assert!(model_values.contains(&"claude-sonnet-4-5"));
}

#[test]
fn legacy_models_catalog_is_emitted_alongside_config_options() {
    let state = SessionUiState {
        provider_name: Some("deepseek".to_string()),
        model: Some("deepseek-v4-flash".to_string()),
        available_models: vec!["deepseek-v4-pro".to_string()],
        reasoning_effort: Some("high".to_string()),
        ..Default::default()
    };
    let mut result = json!({"sessionId": "s1"});
    insert_session_configuration(&mut result, &state);

    assert!(result["configOptions"].is_array());
    assert_eq!(result["models"]["currentModelId"], "deepseek-v4-flash");
    let ids: Vec<&str> = result["models"]["availableModels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|model| model["modelId"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["deepseek-v4-flash", "deepseek-v4-pro"]);
}

#[test]
fn model_catalog_refreshes_available_models_without_erasing_missing_state() {
    let mut state = SessionUiState {
        provider_name: Some("opencode-openference".to_string()),
        model: Some("GLM-5.3".to_string()),
        available_models: vec!["GLM-5.3".to_string()],
        reasoning_effort: Some("high".to_string()),
        ..Default::default()
    };

    apply_model_catalog(
        &mut state,
        None,
        None,
        vec!["GLM-5.3".to_string(), "GLM-5.2".to_string()],
        Vec::new(),
        None,
    );

    assert_eq!(state.provider_name.as_deref(), Some("opencode-openference"));
    assert_eq!(state.model.as_deref(), Some("GLM-5.3"));
    assert_eq!(state.available_models, ["GLM-5.3", "GLM-5.2"]);
    assert_eq!(state.reasoning_effort.as_deref(), Some("high"));
}

#[test]
fn config_options_empty_without_model_state() {
    let options = session_config_options(&SessionUiState::default());
    assert!(options.is_empty());
}

#[test]
fn context_limit_falls_back_to_default_for_unknown_models() {
    let state = SessionUiState {
        provider_name: Some("mystery".to_string()),
        model: Some("mystery-model-9000".to_string()),
        available_models: Vec::new(),
        reasoning_effort: None,
        ..Default::default()
    };
    assert_eq!(
        state.context_limit(),
        crate::provider::DEFAULT_CONTEXT_LIMIT as u64
    );
}

#[test]
fn acp_turn_outcome_maps_terminal_limits_and_refusals() {
    use crate::protocol::TurnStopReason;
    let limit = |raw: Option<&str>, msg: &str| ServerEvent::TurnStopped {
        reason: TurnStopReason::LimitReached,
        message: msg.to_string(),
        provider_stop_reason: raw.map(str::to_string),
    };
    let mut o = TurnOutcome::default();
    o.observe(&ServerEvent::Ack { id: 7 }, 7);
    assert_eq!(o.stop_reason(false), "end_turn");
    o.observe(&limit(Some("max_tokens"), "truncated"), 7);
    assert_eq!(o.stop_reason(false), "max_tokens");
    // A continued model request clears an intermediate limit.
    o.observe(&ServerEvent::RetryRollback { attempt: 1, max: 3 }, 7);
    assert_eq!(o.stop_reason(false), "end_turn");
    o.observe(&limit(Some("max_turn_requests"), "limit"), 7);
    assert_eq!(o.stop_reason(false), "max_turn_requests");

    let mut o = TurnOutcome::default();
    o.observe(&ServerEvent::Ack { id: 7 }, 7);
    o.observe(
        &ServerEvent::ProviderGuardrail {
            stop_reason: Some("refusal".into()),
            message: "blocked".into(),
        },
        7,
    );
    assert_eq!(o.stop_reason(false), "refusal");
    // Cancellation wins over everything for the cancelled prompt.
    assert_eq!(o.stop_reason(true), "cancelled");

    // Non-refusal provider notices are not refusals.
    let mut o = TurnOutcome::default();
    o.observe(
        &ServerEvent::ProviderGuardrail {
            stop_reason: Some("end_turn".into()),
            message: "empty".into(),
        },
        7,
    );
    assert_eq!(o.stop_reason(false), "end_turn");
}

#[test]
fn acp_turn_outcome_ignores_stale_interrupt_before_ack() {
    let mut o = TurnOutcome::default();
    o.observe(&ServerEvent::Interrupted, 9);
    o.observe(&ServerEvent::Ack { id: 9 }, 9);
    assert_eq!(o.stop_reason(false), "end_turn");
    o.observe(&ServerEvent::Interrupted, 9);
    assert_eq!(o.stop_reason(false), "cancelled");
}
