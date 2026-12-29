use super::*;
use crate::cli::acp::poke::exchange_poke_control;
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
            // Stop after the subscription, without needing a live provider or daemon.
            let response = json!({"type": "error", "id": id, "message": "subscription captured"});
            writer
                .write_all(format!("{response}\n").as_bytes())
                .await
                .unwrap();
        });
        let runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);
        let cwd = PathBuf::from("/acp-test");
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            if resume {
                runtime
                    .attach_existing_session_connected(
                        "existing".into(),
                        cwd,
                        false,
                        reader,
                        writer,
                    )
                    .await
            } else {
                runtime
                    .create_new_session_connected(cwd, reader, writer)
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
        let previous_home = jcode_env::var_os("JCODE_HOME");
        let previous_runtime_dir = jcode_env::var_os("JCODE_RUNTIME_DIR");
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

#[cfg(unix)]
fn spawn_fake_acp_daemon(
    listener: tokio::net::UnixListener,
) -> tokio::sync::oneshot::Receiver<Value> {
    let (prompt_tx, prompt_rx) = tokio::sync::oneshot::channel::<Value>();
    tokio::spawn(async move {
        let mut prompt_tx = Some(prompt_tx);
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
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
                    && let Some(tx) = prompt_tx.take()
                {
                    let _ = tx.send(request.clone());
                }
                let Some(id) = request.get("id") else {
                    continue;
                };
                let response = json!({"type": "done", "id": id});
                if writer
                    .write_all(format!("{response}\n").as_bytes())
                    .await
                    .is_err()
                {
                    break;
                }
            }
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

    runtime
        .handle_session_prompt(JsonRpcMessage {
            id: Some(json!(2)),
            method: Some("session/prompt".into()),
            params: json!({
                "sessionId": child_id,
                "prompt": [
                    {"type": "text", "text": "continue in the fork"},
                    {"type": "resource", "resource": {
                        "uri": "file:///demo.mp4", "mimeType": "video/mp4", "blob": "AAAAGGZ0eXBpc29tAAAAAGlzb21tcDQy"
                    }}
                ]
            }),
        })
        .await
        .expect("prompt should be accepted");

    let prompt = tokio::time::timeout(std::time::Duration::from_secs(2), prompt_rx)
        .await
        .expect("prompt should reach the forked connection")
        .expect("fake daemon should observe the prompt");
    assert_eq!(prompt["content"], "continue in the fork");
    assert_eq!(
        prompt["images"],
        json!([["video/mp4", "AAAAGGZ0eXBpc29tAAAAAGlzb21tcDQy"]])
    );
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

#[path = "prompt_content_tests.rs"]
mod prompt_content_tests;

#[test]
fn initialize_standard_omits_jcode_meta() {
    let result = initialize_result(&json!({"protocolVersion": 1}), AcpProfile::Standard);
    assert_eq!(result["protocolVersion"], 1);
    assert!(result["agentCapabilities"].get("_meta").is_none());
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
    assert!(
        validate_session_fork_params(
            &json!({"sessionId": "s", "mcpServers": [{"name": "server"}]})
        )
        .unwrap_err()
        .contains("not supported")
    );
    assert!(
        validate_session_fork_params(&json!({"sessionId": "s", "mcpServers": "server"}))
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
fn non_empty_mcp_servers_are_tolerated_until_session_scoped_mcp_is_supported() {
    let params = json!({"mcpServers": [{"name": "fs"}]});
    assert!(validate_acp_mcp_servers(&params).is_ok());

    let params = json!({"mcpServers": []});
    assert!(validate_acp_mcp_servers(&params).is_ok());
}

#[test]
fn advertised_commands_cover_all_acp_daemon_model_controls() {
    let commands = acp_available_commands();
    let names: Vec<&str> = commands
        .iter()
        .map(|command| command["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["model", "models", "effort", "poke"]);
    assert_eq!(commands[0]["input"]["hint"], "model id (optional)");
    assert!(commands[1].get("input").is_none());
    assert!(
        commands[2]["input"]["hint"]
            .as_str()
            .unwrap()
            .contains("high")
    );
    assert_eq!(commands[3]["type"], "command");
    assert!(
        commands[3]["input"]["hint"]
            .as_str()
            .unwrap()
            .contains("status")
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

#[test]
fn poke_slash_command_parses_with_optional_argument() {
    assert_eq!(
        parse_acp_slash_command("/poke").unwrap().unwrap(),
        AcpSlashCommand::Poke(None)
    );
    assert_eq!(
        parse_acp_slash_command("/poke on").unwrap().unwrap(),
        AcpSlashCommand::Poke(Some("on".to_string()))
    );
    assert!(parse_acp_slash_command("/pokefoo").is_none());
    assert!(parse_acp_slash_command("poke").is_none());
    assert!(parse_acp_slash_command(" /poke").is_none());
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
    assert_eq!(names, ["interrogate"]);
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
fn config_options_current_model_prepended_when_not_listed() {
    let state = SessionUiState {
        provider_name: Some("anthropic".to_string()),
        model: Some("claude-opus-4-6".to_string()),
        available_models: vec!["claude-sonnet-4-5".to_string()],
        reasoning_effort: None,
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

/// A stand-in for the shared daemon on a private socket, so tests can drop
/// connections the way a daemon restart does (#2116).
#[cfg(unix)]
mod reconnect {
    use super::*;
    use std::future::Future;
    use tokio::net::UnixListener;
    use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

    const SESSION: &str = "session_reconnect";

    struct FakeConn {
        reader: BufReader<OwnedReadHalf>,
        writer: OwnedWriteHalf,
    }

    impl FakeConn {
        async fn accept(listener: &UnixListener) -> Self {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, writer) = stream.into_split();
            Self {
                reader: BufReader::new(reader),
                writer,
            }
        }

        async fn read(&mut self) -> Request {
            let mut line = String::new();
            self.reader.read_line(&mut line).await.unwrap();
            serde_json::from_str(&line).unwrap()
        }

        async fn write(&mut self, event: Value) {
            self.writer
                .write_all(format!("{event}\n").as_bytes())
                .await
                .unwrap();
        }

        /// Answer the subscription a reattaching ACP session sends.
        async fn accept_reattach(listener: &UnixListener) -> Self {
            let mut conn = Self::accept(listener).await;
            let Request::Subscribe {
                id,
                target_session_id,
                ..
            } = conn.read().await
            else {
                panic!("expected a reattach subscription");
            };
            assert_eq!(target_session_id.as_deref(), Some(SESSION));
            conn.write(json!({
                "type": "history", "id": id, "session_id": SESSION,
                "messages": [], "provider_model": "reattached-model",
            }))
            .await;
            conn.write(json!({"type": "done", "id": id})).await;
            conn
        }

        /// Read one prompt and complete it immediately.
        async fn complete_prompt(&mut self) {
            let Request::Message { id, content, .. } = self.read().await else {
                panic!("expected the prompt message");
            };
            assert_eq!(content, "hello");
            self.write(json!({"type": "ack", "id": id})).await;
            self.write(json!({"type": "done", "id": id})).await;
        }
    }

    struct Harness {
        runtime: AcpRuntime,
        listener: UnixListener,
        output: BufReader<tokio::io::DuplexStream>,
        _dir: tempfile::TempDir,
    }

    impl Harness {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let socket = dir.path().join("daemon.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let (sink, output) = tokio::io::duplex(1 << 16);
            let mut runtime =
                AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);
            runtime.socket_override = Some(socket);
            runtime.stdout = Arc::new(Mutex::new(Box::new(sink)));
            Self {
                runtime,
                listener,
                output: BufReader::new(output),
                _dir: dir,
            }
        }

        /// A registered ACP session plus the daemon end of its connection.
        async fn session(&self) -> (Arc<DaemonSession>, FakeConn) {
            let (connected, conn) = tokio::join!(
                self.runtime.connect_daemon(),
                FakeConn::accept(&self.listener)
            );
            let (reader, writer) = connected.unwrap();
            let session = Arc::new(
                DaemonSession::new(SESSION.to_string(), reader, writer, 2)
                    .with_working_dir(PathBuf::from("/acp-test")),
            );
            self.runtime
                .sessions
                .lock()
                .await
                .insert(SESSION.into(), Arc::clone(&session));
            (session, conn)
        }

        async fn prompt(&self, session: &Arc<DaemonSession>) -> Result<()> {
            session.prompt_running.store(true, Ordering::SeqCst);
            self.runtime
                .run_prompt(json!(7), Arc::clone(session), "hello".into(), vec![], None)
                .await
        }

        async fn next_output(&mut self) -> Value {
            let mut line = String::new();
            self.output.read_line(&mut line).await.unwrap();
            serde_json::from_str(&line).unwrap()
        }

        async fn expect_reattach_update(&mut self) {
            let update = timed(self.next_output()).await;
            assert_eq!(
                update["params"]["update"]["sessionUpdate"],
                "config_option_update"
            );
            let options = update["params"]["update"]["configOptions"]
                .as_array()
                .unwrap();
            let model = options
                .iter()
                .find(|option| option["id"] == CONFIG_ID_MODEL)
                .unwrap();
            assert_eq!(model["currentValue"], "reattached-model");
        }
    }

    async fn timed<T>(future: impl Future<Output = T>) -> T {
        tokio::time::timeout(std::time::Duration::from_secs(10), future)
            .await
            .expect("reconnect test timed out")
    }

    #[tokio::test]
    async fn idle_session_reattaches_after_daemon_restart() {
        let mut harness = Harness::new();
        let (session, first) = harness.session().await;
        // The daemon restarts while the agent is idle: its end of the socket closes.
        drop(first);

        let daemon = async {
            let mut conn = FakeConn::accept_reattach(&harness.listener).await;
            conn.complete_prompt().await;
            conn
        };
        let (result, _conn) = timed(async { tokio::join!(harness.prompt(&session), daemon) }).await;
        result.expect("prompt after a daemon restart should reattach and succeed");

        harness.expect_reattach_update().await;
        let response = timed(harness.next_output()).await;
        assert_eq!(response["id"], 7);
        assert_eq!(response["result"]["stopReason"], "end_turn");
        assert_eq!(
            session.ui_state.lock().await.model.as_deref(),
            Some("reattached-model")
        );
        assert!(!session.prompt_running.load(Ordering::SeqCst));
    }

    /// Once the daemon has read a prompt, whether it ran is unknown, so the
    /// bridge must not resend it, with or without an Ack. The session must
    /// still work for the next prompt.
    #[tokio::test]
    async fn prompt_taken_before_restart_is_not_resent_but_session_recovers() {
        for acked in [false, true] {
            let mut harness = Harness::new();
            let (session, mut first) = harness.session().await;

            let daemon = async {
                let Request::Message { id, .. } = first.read().await else {
                    panic!("expected the prompt message");
                };
                if acked {
                    first.write(json!({"type": "ack", "id": id})).await;
                }
                // The daemon restarts after taking the prompt.
                drop(first);
                FakeConn::accept_reattach(&harness.listener).await
            };
            let (result, mut conn) =
                timed(async { tokio::join!(harness.prompt(&session), daemon) }).await;
            let err = result.expect_err("a prompt the daemon took must not be resent");
            assert!(
                format!("{err:#}").contains("resend the prompt"),
                "unexpected error: {err:#}"
            );
            assert!(!session.prompt_running.load(Ordering::SeqCst));
            harness.expect_reattach_update().await;

            let (result, ()) =
                timed(async { tokio::join!(harness.prompt(&session), conn.complete_prompt()) })
                    .await;
            result.expect("the reattached session should accept new prompts");
            let response = timed(harness.next_output()).await;
            assert_eq!(response["result"]["stopReason"], "end_turn");
        }
    }

    /// A config change on a dead connection used to propagate the I/O error
    /// out of the request loop and end the `jcode acp` process.
    #[tokio::test]
    async fn set_config_option_reattaches_instead_of_exiting() {
        let mut harness = Harness::new();
        let (_session, first) = harness.session().await;
        drop(first);

        let daemon = async {
            let mut conn = FakeConn::accept_reattach(&harness.listener).await;
            let Request::SetModel { id, model } = conn.read().await else {
                panic!("expected the retried model change");
            };
            conn.write(json!({
                "type": "model_changed", "id": id, "model": model,
            }))
            .await;
            conn
        };
        let message = JsonRpcMessage {
            id: Some(json!(3)),
            method: Some("session/set_config_option".into()),
            params: json!({"sessionId": SESSION, "configId": CONFIG_ID_MODEL, "value": "picked"}),
        };
        let (result, _conn) = timed(async {
            tokio::join!(harness.runtime.handle_set_config_option(message), daemon)
        })
        .await;
        result.expect("a dead daemon connection must not end the ACP process");

        harness.expect_reattach_update().await;
        let response = timed(harness.next_output()).await;
        assert_eq!(response["id"], 3);
        let options = response["result"]["configOptions"].as_array().unwrap();
        let model = options
            .iter()
            .find(|option| option["id"] == CONFIG_ID_MODEL)
            .unwrap();
        assert_eq!(model["currentValue"], "picked");
    }

    /// When the daemon does not come back, the request fails with a JSON-RPC
    /// error naming the failed reattach, and the ACP process keeps running.
    #[tokio::test]
    async fn failed_reattach_is_reported_not_fatal() {
        let mut harness = Harness::new();
        let (session, first) = harness.session().await;
        drop(first);
        // The daemon never comes back.
        std::fs::remove_file(harness.runtime.socket_override.as_ref().unwrap()).unwrap();

        let message = JsonRpcMessage {
            id: Some(json!(4)),
            method: Some("session/set_config_option".into()),
            params: json!({"sessionId": SESSION, "configId": CONFIG_ID_EFFORT, "value": "high"}),
        };
        timed(harness.runtime.handle_set_config_option(message))
            .await
            .expect("a failed reattach must not end the ACP process");
        let response = timed(harness.next_output()).await;
        assert_eq!(response["id"], 4);
        let error = response["error"]["message"].as_str().unwrap();
        assert!(error.contains("reattaching"), "unexpected error: {error}");

        let err = timed(harness.prompt(&session))
            .await
            .expect_err("prompt cannot succeed without a daemon");
        assert!(format!("{err:#}").contains("reattaching"), "{err:#}");
        assert!(!session.prompt_running.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn cancel_during_reattach_is_not_lost() {
        let mut harness = Harness::new();
        let (session, first) = harness.session().await;
        drop(first);

        let daemon = async {
            let mut conn = FakeConn::accept(&harness.listener).await;
            let Request::Subscribe { id, .. } = conn.read().await else {
                panic!("expected a reattach subscription");
            };
            // Cancel while the reattach waits on the daemon. The dead socket
            // cannot deliver it, so the retried prompt must honor it instead.
            harness
                .runtime
                .handle_session_cancel(JsonRpcMessage {
                    id: None,
                    method: Some("session/cancel".into()),
                    params: json!({"sessionId": SESSION}),
                })
                .await
                .unwrap();
            conn.write(json!({
                "type": "history", "id": id, "session_id": SESSION,
                "messages": [], "provider_model": "reattached-model",
            }))
            .await;
            conn.write(json!({"type": "done", "id": id})).await;
            conn
        };
        let (result, mut conn) =
            timed(async { tokio::join!(harness.prompt(&session), daemon) }).await;
        result.expect("cancellation during reattach should complete normally");
        harness.expect_reattach_update().await;
        let response = timed(harness.next_output()).await;
        assert_eq!(response["result"]["stopReason"], "cancelled");
        let mut line = String::new();
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(50),
                conn.reader.read_line(&mut line),
            )
            .await
            .is_err(),
            "cancelled prompt reached the restored daemon: {line}"
        );

        let (result, ()) =
            timed(async { tokio::join!(harness.prompt(&session), conn.complete_prompt()) }).await;
        result.expect("cancellation must not poison the next prompt");
        let response = timed(harness.next_output()).await;
        assert_eq!(response["result"]["stopReason"], "end_turn");
    }

    /// The daemon keeps `supports_server_failover` per connection, so a
    /// session reattached after a daemon restart must advertise it again or a
    /// rate-limited account stops falling back to the pool (#2009).
    #[tokio::test]
    async fn reattached_session_keeps_server_account_failover() {
        let mut harness = Harness::new();
        let (session, first) = harness.session().await;
        drop(first);

        let daemon = async {
            let mut conn = FakeConn::accept(&harness.listener).await;
            let Request::Subscribe {
                id,
                supports_server_failover,
                target_session_id,
                ..
            } = conn.read().await
            else {
                panic!("expected a reattach subscription");
            };
            assert_eq!(target_session_id.as_deref(), Some(SESSION));
            conn.write(json!({
                "type": "history", "id": id, "session_id": SESSION,
                "messages": [], "provider_model": "reattached-model",
            }))
            .await;
            conn.write(json!({"type": "done", "id": id})).await;
            conn.complete_prompt().await;
            supports_server_failover
        };
        let (result, supports_server_failover) =
            timed(async { tokio::join!(harness.prompt(&session), daemon) }).await;
        result.expect("prompt after a daemon restart should reattach and succeed");
        assert!(
            supports_server_failover,
            "reattached ACP sessions must keep delegating account failover to the daemon"
        );
        harness.expect_reattach_update().await;
    }

    /// A generic slash command like `/model` claims the session like any
    /// other prompt; it must release that claim when it finishes, or every
    /// later ordinary prompt fails with "already processing a prompt".
    #[tokio::test]
    async fn slash_command_releases_the_session_for_later_prompts() {
        let mut harness = Harness::new();
        let (session, mut conn) = harness.session().await;

        let daemon = async {
            let Request::SetModel { id, model } = conn.read().await else {
                panic!("expected the model change request");
            };
            conn.write(json!({
                "type": "model_changed", "id": id, "model": model,
            }))
            .await;
            conn
        };
        session.prompt_running.store(true, Ordering::SeqCst);
        let slash = harness.runtime.run_prompt(
            json!(7),
            Arc::clone(&session),
            "/model picked".into(),
            vec![],
            None,
        );
        let (result, mut conn) = timed(async { tokio::join!(slash, daemon) }).await;
        result.expect("/model must complete its turn");

        // The config update and the command's reply chunk precede the result.
        let update = timed(harness.next_output()).await;
        assert_eq!(
            update["params"]["update"]["sessionUpdate"],
            "config_option_update"
        );
        let chunk = timed(harness.next_output()).await;
        assert_eq!(chunk["method"], "session/update");
        let response = timed(harness.next_output()).await;
        assert_eq!(response["id"], 7);
        assert_eq!(response["result"]["stopReason"], "end_turn");
        assert!(!session.prompt_running.load(Ordering::SeqCst));

        // The session must accept the next ordinary prompt.
        let (result, ()) =
            timed(async { tokio::join!(harness.prompt(&session), conn.complete_prompt()) }).await;
        result.expect("a later prompt must not be blocked by the slash command");
        let response = timed(harness.next_output()).await;
        assert_eq!(response["result"]["stopReason"], "end_turn");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn exchange_poke_control_returns_matching_result() {
    let (client, peer) = tokio::net::UnixStream::pair().unwrap();
    let (reader, writer) = client.into_split();
    let session = DaemonSession::new("session".into(), reader, writer, 1);
    let (peer_reader, mut peer_writer) = peer.into_split();
    tokio::spawn(async move {
        let mut reader = BufReader::new(peer_reader);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        let event = ServerEvent::RuntimeCommandResult {
            id: 1,
            command: "poke".into(),
            data: json!({"started": false}),
            message: "poke is off".into(),
        };
        let mut json = serde_json::to_string(&event).unwrap();
        json.push('\n');
        peer_writer.write_all(json.as_bytes()).await.unwrap();
    });
    let runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);
    let (id, data, message) = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        exchange_poke_control(&runtime, &session, Some("off".into())),
    )
    .await
    .expect("result must arrive")
    .unwrap();
    assert_eq!(id, 1);
    assert_eq!(data, json!({"started": false}));
    assert_eq!(message, "poke is off");
}

#[cfg(unix)]
#[tokio::test]
async fn exchange_poke_control_bails_on_error() {
    let (client, peer) = tokio::net::UnixStream::pair().unwrap();
    let (reader, writer) = client.into_split();
    let session = DaemonSession::new("session".into(), reader, writer, 1);
    let (peer_reader, mut peer_writer) = peer.into_split();
    tokio::spawn(async move {
        let mut reader = BufReader::new(peer_reader);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        let event = ServerEvent::Error {
            id: 1,
            message: "loop not running".into(),
            retry_after_secs: None,
        };
        let mut json = serde_json::to_string(&event).unwrap();
        json.push('\n');
        peer_writer.write_all(json.as_bytes()).await.unwrap();
    });
    let runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        exchange_poke_control(&runtime, &session, Some("status".into())),
    )
    .await
    .expect("error must arrive");
    assert!(result.is_err());
    assert!(format!("{:#}", result.unwrap_err()).contains("loop not running"));
}

#[cfg(unix)]
#[tokio::test]
async fn drain_queued_poke_commands_replays_in_fifo_order() {
    let (client, peer) = tokio::net::UnixStream::pair().unwrap();
    let (reader, writer) = client.into_split();
    let session = Arc::new(DaemonSession::new("session".into(), reader, writer, 1));
    let (peer_reader, mut peer_writer) = peer.into_split();
    let seen = Arc::new(std::sync::Mutex::new(Vec::<Vec<String>>::new()));
    let seen_writer = Arc::clone(&seen);
    tokio::spawn(async move {
        let mut reader = BufReader::new(peer_reader);
        for id in [1u64, 2u64] {
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let request: Request = serde_json::from_str(&line).unwrap();
            let Request::RuntimeCommand { args, .. } = request else {
                panic!("expected poke runtime command");
            };
            seen_writer.lock().unwrap().push(args);
            let event = ServerEvent::RuntimeCommandResult {
                id,
                command: "poke".into(),
                data: json!({"started": false}),
                message: "ok".into(),
            };
            let mut json = serde_json::to_string(&event).unwrap();
            json.push('\n');
            peer_writer.write_all(json.as_bytes()).await.unwrap();
        }
    });
    let runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);
    session
        .queued_poke_commands
        .lock()
        .await
        .push_back((json!(1), Some("off".into())));
    session
        .queued_poke_commands
        .lock()
        .await
        .push_back((json!(2), Some("on".into())));
    // Simulate the turn's cleanup releasing ownership before the drain.
    session.prompt_running.store(false, Ordering::SeqCst);

    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        Box::pin(runtime.drain_queued_poke_commands(&session)).await
    })
    .await
    .expect("drain must finish")
    .unwrap();

    let seen = seen.lock().unwrap();
    assert_eq!(
        *seen,
        vec![vec!["off".to_string()], vec!["on".to_string()]],
        "queued poke controls must replay in arrival order"
    );
    assert!(session.queued_poke_commands.lock().await.is_empty());
    assert!(!session.prompt_running.load(Ordering::SeqCst));
}

#[cfg(unix)]
#[tokio::test]
async fn drain_queued_poke_commands_does_not_steal_ownership() {
    let (client, _peer) = tokio::net::UnixStream::pair().unwrap();
    let (reader, writer) = client.into_split();
    let session = Arc::new(DaemonSession::new("session".into(), reader, writer, 1));
    let runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);

    session.prompt_running.store(true, Ordering::SeqCst);
    session
        .queued_poke_commands
        .lock()
        .await
        .push_back((json!(7), Some("status".into())));

    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        Box::pin(runtime.drain_queued_poke_commands(&session)).await
    })
    .await
    .expect("drain must finish")
    .unwrap();

    let queue = session.queued_poke_commands.lock().await;
    assert_eq!(queue.front(), Some(&(json!(7), Some("status".into()))));
    assert!(session.prompt_running.load(Ordering::SeqCst));
}

#[cfg(unix)]
#[tokio::test]
async fn drain_queued_poke_commands_leaves_foreign_claims_alone() {
    let (client, _peer) = tokio::net::UnixStream::pair().unwrap();
    let (reader, writer) = client.into_split();
    let session = Arc::new(DaemonSession::new("session".into(), reader, writer, 1));
    let runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);

    // A foreign prompt claimed the reader after this turn released it.
    session.prompt_running.store(true, Ordering::SeqCst);
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        Box::pin(runtime.drain_queued_poke_commands(&session)).await
    })
    .await
    .expect("drain must finish")
    .unwrap();
    // The drain saw an empty queue; it must not release the other prompt's claim.
    assert!(session.prompt_running.load(Ordering::SeqCst));
}

#[cfg(unix)]
#[tokio::test]
async fn enqueue_poke_control_coalesces_duplicate_args() {
    let (client, _peer) = tokio::net::UnixStream::pair().unwrap();
    let (reader, writer) = client.into_split();
    let session = Arc::new(DaemonSession::new("session".into(), reader, writer, 1));
    let (sink, output) = tokio::io::duplex(1 << 16);
    let mut output = BufReader::new(output);
    let mut runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);
    runtime.stdout = Arc::new(Mutex::new(Box::new(sink)));
    session.prompt_running.store(true, Ordering::SeqCst);

    assert!(
        runtime
            .enqueue_poke_control(&session, json!(1), Some("on".into()))
            .await
            .unwrap()
    );
    assert!(
        runtime
            .enqueue_poke_control(&session, json!(2), Some("on".into()))
            .await
            .unwrap()
    );

    let queue = session.queued_poke_commands.lock().await;
    assert_eq!(
        queue.len(),
        1,
        "duplicate poke args must coalesce to one entry"
    );
    assert_eq!(
        queue[0],
        (json!(2), Some("on".into())),
        "newest rpc id wins"
    );
    drop(queue);

    // The superseded request must get an immediate error response.
    let mut line = String::new();
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        use tokio::io::AsyncBufReadExt;
        output.read_line(&mut line).await.unwrap();
    })
    .await
    .expect("superseded poke must get a response");
    let response: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(response["id"], json!(1));
    assert!(response.get("error").is_some());
}

#[cfg(unix)]
#[tokio::test]
async fn enqueue_poke_control_caps_queue_size() {
    let (client, _peer) = tokio::net::UnixStream::pair().unwrap();
    let (reader, writer) = client.into_split();
    let session = Arc::new(DaemonSession::new("session".into(), reader, writer, 1));
    let (sink, output) = tokio::io::duplex(1 << 16);
    let mut output = BufReader::new(output);
    let mut runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);
    runtime.stdout = Arc::new(Mutex::new(Box::new(sink)));
    session.prompt_running.store(true, Ordering::SeqCst);

    for id in 1..=(POKE_QUEUE_CAP as u64 + 2) {
        let arg = Some(format!("arg{id}"));
        assert!(
            runtime
                .enqueue_poke_control(&session, json!(id), arg)
                .await
                .unwrap()
        );
    }

    let queue = session.queued_poke_commands.lock().await;
    assert_eq!(
        queue.len(),
        POKE_QUEUE_CAP,
        "queue must be capped instead of growing per poke"
    );
    assert_eq!(queue.front().unwrap().0, json!(1));
    drop(queue);

    // Overflow requests must get an immediate error response.
    let mut lines = String::new();
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        use tokio::io::AsyncBufReadExt;
        for _ in 0..2 {
            let mut line = String::new();
            output.read_line(&mut line).await.unwrap();
            lines.push_str(&line);
        }
    })
    .await
    .expect("overflowed pokes must get responses");
    for id in [POKE_QUEUE_CAP as u64 + 1, POKE_QUEUE_CAP as u64 + 2] {
        let found = lines
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .any(|response| response["id"] == json!(id) && response.get("error").is_some());
        assert!(found, "overflow poke {id} must get an error response");
    }
}

#[cfg(unix)]
mod poke_reconnect {
    use super::*;
    use std::future::Future;
    use tokio::net::UnixListener;
    use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

    const SESSION: &str = "session_poke_reconnect";

    struct FakeConn {
        reader: BufReader<OwnedReadHalf>,
        writer: OwnedWriteHalf,
        requests: Option<Arc<std::sync::Mutex<Vec<Request>>>>,
    }

    impl FakeConn {
        async fn accept(
            listener: &UnixListener,
            requests: Arc<std::sync::Mutex<Vec<Request>>>,
        ) -> Self {
            let (stream, _) = listener.accept().await.unwrap();
            let (reader, writer) = stream.into_split();
            Self {
                reader: BufReader::new(reader),
                writer,
                requests: Some(requests),
            }
        }

        /// Wrap an already-connected daemon end without a request recorder.
        fn from_stream(stream: tokio::net::UnixStream) -> Self {
            let (reader, writer) = stream.into_split();
            Self {
                reader: BufReader::new(reader),
                writer,
                requests: None,
            }
        }

        async fn read(&mut self) -> Request {
            let mut line = String::new();
            self.reader.read_line(&mut line).await.unwrap();
            let request: Request = serde_json::from_str(&line).unwrap();
            if let Some(requests) = &self.requests {
                requests.lock().unwrap().push(request.clone());
            }
            request
        }

        async fn write(&mut self, event: Value) {
            self.writer
                .write_all(format!("{event}\n").as_bytes())
                .await
                .unwrap();
        }

        /// Answer the subscription a reattaching ACP session sends, then
        /// hand back the connection for scripted exchanges.
        async fn accept_reattach(
            listener: &UnixListener,
            requests: Arc<std::sync::Mutex<Vec<Request>>>,
        ) -> Self {
            let mut conn = Self::accept(listener, requests).await;
            let Request::Subscribe {
                id,
                target_session_id,
                ..
            } = conn.read().await
            else {
                panic!("expected a reattach subscription");
            };
            assert_eq!(target_session_id.as_deref(), Some(SESSION));
            conn.write(json!({
                "type": "history", "id": id, "session_id": SESSION,
                "messages": [], "provider_model": "reattached-model",
            }))
            .await;
            conn.write(json!({"type": "done", "id": id})).await;
            conn
        }

        /// Serve one poke runtime command with `data`/`message`.
        async fn serve_poke(&mut self, data: Value, message: &str) {
            let Request::RuntimeCommand { id, .. } = self.read().await else {
                panic!("expected a poke runtime command");
            };
            self.write(json!({
                "type": "runtime_command_result", "id": id,
                "command": "poke", "data": data, "message": message,
            }))
            .await;
        }

        /// Consume the `Cancel` request `session/cancel` writes to the daemon
        /// while the exchange owns the reader.
        async fn serve_cancel_ack(&mut self) {
            let Request::Cancel { .. } = self.read().await else {
                panic!("expected the cancel request");
            };
        }
    }

    struct Harness {
        runtime: AcpRuntime,
        listener: UnixListener,
        output: BufReader<tokio::io::DuplexStream>,
        _dir: tempfile::TempDir,
    }

    impl Harness {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let socket = dir.path().join("daemon.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let (sink, output) = tokio::io::duplex(1 << 16);
            let mut runtime =
                AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);
            runtime.socket_override = Some(socket);
            runtime.stdout = Arc::new(Mutex::new(Box::new(sink)));
            Self {
                runtime,
                listener,
                output: BufReader::new(output),
                _dir: dir,
            }
        }

        /// A registered ACP session plus the daemon end of its connection,
        /// already wrapped as a FakeConn.
        async fn session(&self) -> (Arc<DaemonSession>, FakeConn) {
            let (connected, conn) = tokio::join!(
                self.runtime.connect_daemon(),
                listener_accept(&self.listener),
            );
            let (reader, writer) = connected.unwrap();
            let session = Arc::new(
                DaemonSession::new(SESSION.to_string(), reader, writer, 2)
                    .with_working_dir(PathBuf::from("/acp-test")),
            );
            self.runtime
                .sessions
                .lock()
                .await
                .insert(SESSION.into(), Arc::clone(&session));
            let conn = FakeConn::from_stream(conn);
            (session, conn)
        }

        /// Run `/poke <arg>` as if dispatched from run_prompt, with the
        /// prompt-ownership claim handle_session_prompt takes.
        async fn poke(
            &self,
            session: &Arc<DaemonSession>,
            rpc_id: u64,
            arg: Option<&str>,
        ) -> Result<()> {
            session.prompt_running.store(true, Ordering::SeqCst);
            self.runtime
                .run_poke_command(json!(rpc_id), Arc::clone(session), arg.map(str::to_string))
                .await
        }

        async fn next_output(&mut self) -> Value {
            let mut line = String::new();
            self.output.read_line(&mut line).await.unwrap();
            serde_json::from_str(&line).unwrap()
        }
    }

    async fn listener_accept(listener: &UnixListener) -> tokio::net::UnixStream {
        listener.accept().await.unwrap().0
    }

    async fn timed<T>(future: impl Future<Output = T>) -> T {
        tokio::time::timeout(std::time::Duration::from_secs(10), future)
            .await
            .expect("poke reconnect test timed out")
    }

    async fn expect_reattach_update(output: &mut BufReader<tokio::io::DuplexStream>) {
        let mut line = String::new();
        timed(async {
            use tokio::io::AsyncBufReadExt;
            output.read_line(&mut line).await.unwrap();
        })
        .await;
        let update: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(
            update["params"]["update"]["sessionUpdate"], "config_option_update",
            "expected the reattach's config option update first, got: {update}"
        );
    }

    #[tokio::test]
    async fn poke_status_on_dead_idle_socket_reattaches_and_retries() {
        let mut harness = Harness::new();
        let (session, first) = harness.session().await;
        // The daemon restarts while the session is idle: its socket end closes.
        drop(first);

        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let daemon = async {
            let mut conn =
                FakeConn::accept_reattach(&harness.listener, Arc::clone(&requests)).await;
            conn.serve_poke(json!({"started": false}), "poke is on, no turn in flight")
                .await;
            conn
        };
        let (result, _conn) =
            timed(async { tokio::join!(harness.poke(&session, 7, Some("status")), daemon) }).await;
        result.expect("/poke status after a daemon restart must reattach and succeed");

        expect_reattach_update(&mut harness.output).await;
        let notification = timed(harness.next_output()).await;
        assert_eq!(notification["method"], "session/update");
        assert_eq!(
            notification["params"]["update"]["content"]["text"],
            "poke is on, no turn in flight"
        );
        let response = timed(harness.next_output()).await;
        assert_eq!(response["id"], 7);
        assert_eq!(response["result"]["stopReason"], "end_turn");
        assert!(!session.prompt_running.load(Ordering::SeqCst));

        // The retried control ran on the reattached connection: subscribe
        // plus exactly one poke runtime command.
        let requests = requests.lock().unwrap();
        assert_eq!(
            requests.len(),
            2,
            "requests seen by the daemon: {requests:?}"
        );
        assert!(matches!(requests[0], Request::Subscribe { .. }));
        assert!(matches!(requests[1], Request::RuntimeCommand { .. }));
    }

    /// A bare `/poke` can start a follow-up turn on the daemon side before the
    /// connection drops, so after a reconnect it must never be resent: the
    /// client gets the original failure and keeps the reattached session.
    #[tokio::test]
    async fn bare_poke_on_dead_socket_reattaches_but_never_resends() {
        let mut harness = Harness::new();
        let (session, first) = harness.session().await;
        drop(first);

        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let daemon = async {
            let mut conn =
                FakeConn::accept_reattach(&harness.listener, Arc::clone(&requests)).await;
            // Nothing else is served: any resent poke would hang the test.
            conn
        };
        let (result, _conn) =
            timed(async { tokio::join!(harness.poke(&session, 7, None), daemon) }).await;
        result.expect("the poke error path must reply, not propagate");

        expect_reattach_update(&mut harness.output).await;
        let response = timed(harness.next_output()).await;
        assert_eq!(response["id"], 7);
        let error = response["error"]["message"].as_str().unwrap_or("");
        assert!(
            error.to_ascii_lowercase().contains("disconnected")
                || error.to_ascii_lowercase().contains("broken pipe"),
            "expected the original disconnect failure, got: {error}"
        );
        assert!(!session.prompt_running.load(Ordering::SeqCst));

        // The reattached connection saw only the subscription: the bare poke
        // was never resent.
        let requests = requests.lock().unwrap();
        assert_eq!(
            requests.len(),
            1,
            "bare /poke must not be resent after a reconnect, saw: {requests:?}"
        );
        assert!(matches!(requests[0], Request::Subscribe { .. }));
    }

    /// A poke control forwarded mid-stream must still finish when the
    /// streaming turn ends first: the idle drain routes the daemon's late
    /// reply to the pending ACP request instead of dropping it.
    #[tokio::test]
    async fn pending_poke_reply_settles_after_turn_ends() {
        let mut harness = Harness::new();
        let (session, mut conn) = harness.session().await;
        // The poke harness wires the session directly into the runtime
        // without the register path, so start the idle drain by hand.
        harness.runtime.start_idle_drain(&session);

        // The control was forwarded mid-stream; the turn ended before the
        // daemon answered, so only the pending mapping survives.
        session
            .pending_poke_replies
            .lock()
            .await
            .insert(3, json!(9));

        // Daemon answers after the turn ended; the idle drain is running.
        conn.write(json!({
            "type": "runtime_command_result", "id": 3,
            "command": "poke", "data": {"started": false},
            "message": "poke is off",
        }))
        .await;

        let notification = timed(harness.next_output()).await;
        assert_eq!(notification["method"], "session/update");
        assert_eq!(
            notification["params"]["update"]["content"]["text"],
            "poke is off"
        );
        let response = timed(harness.next_output()).await;
        assert_eq!(response["id"], 9);
        assert_eq!(response["result"]["stopReason"], "end_turn");
        assert!(
            session.pending_poke_replies.lock().await.is_empty(),
            "the settled reply must leave the pending map"
        );
    }

    /// Closing the session rejects poke controls still awaiting their daemon
    /// reply instead of leaving their ACP requests pending forever.
    #[tokio::test]
    async fn session_close_rejects_pending_poke_replies() {
        let mut harness = Harness::new();
        let (session, _conn) = harness.session().await;
        session
            .pending_poke_replies
            .lock()
            .await
            .insert(3, json!(9));

        harness.runtime.reject_pending_poke_replies(&session).await;

        let response = timed(harness.next_output()).await;
        assert_eq!(response["id"], 9);
        assert_eq!(response["error"]["code"], JSONRPC_SERVER_ERROR);
        assert!(
            session.pending_poke_replies.lock().await.is_empty(),
            "rejected replies must leave the pending map"
        );
    }

    /// A `session/cancel` that arrives while the poke exchange owns the reader
    /// must be honoured: the daemon already saw the cancel, so the follow-up
    /// turn reports cancelled instead of being streamed to the client.
    #[tokio::test]
    async fn cancel_during_poke_exchange_is_honoured() {
        let mut harness = Harness::new();
        let (session, mut conn) = harness.session().await;

        let daemon = async {
            let Request::RuntimeCommand { id, .. } = conn.read().await else {
                panic!("expected a poke runtime command");
            };
            // The cancel lands while the exchange owns the reader.
            harness
                .runtime
                .handle_session_cancel(JsonRpcMessage {
                    id: None,
                    method: Some("session/cancel".into()),
                    params: json!({"sessionId": SESSION}),
                })
                .await
                .unwrap();
            // The daemon answers the control and starts the follow-up turn,
            // which still emits trailing output before its terminal events.
            conn.write(json!({
                "type": "runtime_command_result", "id": id,
                "command": "poke", "data": {"started": true},
                "message": "continuing now",
            }))
            .await;
            conn.serve_cancel_ack().await;
            conn.write(json!({
                "type": "text_delta", "id": id, "text": "trailing",
            }))
            .await;
            conn.write(json!({"type": "interrupted", "id": id})).await;
            conn.write(json!({"type": "done", "id": id})).await;
            conn
        };
        let (result, mut conn) =
            timed(async { tokio::join!(harness.poke(&session, 7, None), daemon) }).await;
        result.expect("a cancelled poke follow-up must complete, not fail");

        // The poke control's message is forwarded, then the follow-up's
        // trailing output streams through the same reader before the
        // cancelled response is written.
        let notification = timed(harness.next_output()).await;
        assert_eq!(notification["method"], "session/update");
        let trailing = timed(harness.next_output()).await;
        assert_eq!(
            trailing["params"]["update"]["sessionUpdate"], "agent_message_chunk",
            "trailing follow-up output must be streamed, not dropped"
        );
        assert_eq!(
            trailing["params"]["update"]["content"],
            json!({"type": "text", "text": "trailing"})
        );
        let response = timed(harness.next_output()).await;
        assert_eq!(response["id"], 7);
        assert_eq!(
            response["result"]["stopReason"], "cancelled",
            "a cancel during the exchange must be honoured, got: {response}"
        );
        assert!(!session.prompt_running.load(Ordering::SeqCst));

        // No follow-up turn events were streamed after the cancel.
        let mut line = String::new();
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(50),
                conn.reader.read_line(&mut line),
            )
            .await
            .is_err(),
            "unexpected data after cancel: {line}"
        );

        // The cancelled state must not poison the next prompt.
        let daemon = async {
            let Request::Message { id, content, .. } = conn.read().await else {
                panic!("expected the next prompt");
            };
            assert_eq!(content, "hello");
            conn.write(json!({"type": "ack", "id": id})).await;
            conn.write(json!({"type": "done", "id": id})).await;
            conn
        };
        session.prompt_running.store(true, Ordering::SeqCst);
        let (result, _conn) = timed(async {
            tokio::join!(
                harness.runtime.run_prompt(
                    json!(8),
                    Arc::clone(&session),
                    "hello".into(),
                    vec![],
                    None,
                ),
                daemon
            )
        })
        .await;
        result.expect("cancellation must not poison the next prompt");
        let response = timed(harness.next_output()).await;
        assert_eq!(response["result"]["stopReason"], "end_turn");
    }

    /// Same guarantee for the queued drain path: a queued bare `/poke` that
    /// starts a turn while a cancel arrives mid-exchange streams the
    /// follow-up's remaining output to its terminal event, then replies
    /// cancelled.
    #[tokio::test]
    async fn cancel_during_queued_poke_exchange_is_honoured() {
        let mut harness = Harness::new();
        let (session, mut conn) = harness.session().await;
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        conn.requests = Some(Arc::clone(&requests));

        session
            .queued_poke_commands
            .lock()
            .await
            .push_back((json!(7), None));
        // Simulate the turn's cleanup releasing ownership before the drain.
        session.prompt_running.store(false, Ordering::SeqCst);

        let daemon = async {
            let Request::RuntimeCommand { id, .. } = conn.read().await else {
                panic!("expected a poke runtime command");
            };
            harness
                .runtime
                .handle_session_cancel(JsonRpcMessage {
                    id: None,
                    method: Some("session/cancel".into()),
                    params: json!({"sessionId": SESSION}),
                })
                .await
                .unwrap();
            conn.write(json!({
                "type": "runtime_command_result", "id": id,
                "command": "poke", "data": {"started": true},
                "message": "continuing now",
            }))
            .await;
            conn.serve_cancel_ack().await;
            conn.write(json!({
                "type": "text_delta", "id": id, "text": "trailing",
            }))
            .await;
            conn.write(json!({"type": "interrupted", "id": id})).await;
            conn.write(json!({"type": "done", "id": id})).await;
            conn
        };
        let (result, mut conn) = timed(async {
            tokio::join!(harness.runtime.drain_queued_poke_commands(&session), daemon)
        })
        .await;
        result.expect("the drain must settle the queued poke");

        let notification = timed(harness.next_output()).await;
        assert_eq!(notification["method"], "session/update");
        let trailing = timed(harness.next_output()).await;
        assert_eq!(
            trailing["params"]["update"]["sessionUpdate"], "agent_message_chunk",
            "trailing follow-up output must be streamed, not dropped"
        );
        let response = timed(harness.next_output()).await;
        assert_eq!(response["id"], 7);
        assert_eq!(
            response["result"]["stopReason"], "cancelled",
            "a cancel during the queued exchange must be honoured, got: {response}"
        );
        assert!(!session.prompt_running.load(Ordering::SeqCst));
        assert!(session.queued_poke_commands.lock().await.is_empty());

        // No follow-up turn events were streamed after the cancel.
        let mut line = String::new();
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(50),
                conn.reader.read_line(&mut line),
            )
            .await
            .is_err(),
            "unexpected data after cancel: {line}"
        );
    }

    /// `/poke off` queued while a turn streams must not wait for the whole
    /// continuation loop: the stream forwards it to the daemon mid-turn and
    /// routes the reply back through the same reader, so the control takes
    /// effect between model turns and the client gets its response early.
    #[tokio::test]
    async fn queued_poke_control_is_forwarded_mid_stream() {
        let mut harness = Harness::new();
        let (session, mut conn) = harness.session().await;

        session.prompt_running.store(true, Ordering::SeqCst);
        session
            .queued_poke_commands
            .lock()
            .await
            .push_back((json!(9), Some("off".into())));
        *session.active_prompt_id.lock().await = Some(1);

        let daemon = async {
            // The running turn's first event reaches the reader, then the
            // stream forwards the queued control before its next read.
            conn.write(json!({"type": "text_delta", "id": 1, "text": "turn"}))
                .await;
            let Request::RuntimeCommand { id, args, .. } = conn.read().await else {
                panic!("expected the forwarded poke control");
            };
            assert_eq!(args, vec!["off".to_string()]);
            conn.write(json!({
                "type": "text_delta", "id": 1, "text": " more",
            }))
            .await;
            conn.write(json!({
                "type": "runtime_command_result", "id": id,
                "command": "poke", "data": {"started": false},
                "message": "poke disabled",
            }))
            .await;
            conn.write(json!({"type": "done", "id": 1})).await;
            conn
        };
        let (result, _conn) = timed(async {
            tokio::join!(
                harness.runtime.stream_turn_until_done(
                    &session,
                    json!(1),
                    1,
                    TurnOutcome::default(),
                ),
                daemon,
            )
        })
        .await;
        result.expect("the streamed turn must complete");

        // Turn output still streams, and the control's reply lands as an
        // update plus its own response before the turn's terminal response.
        for text in ["turn", " more"] {
            let chunk = timed(harness.next_output()).await;
            assert_eq!(
                chunk["params"]["update"]["sessionUpdate"],
                "agent_message_chunk"
            );
            assert_eq!(
                chunk["params"]["update"]["content"],
                json!({"type": "text", "text": text})
            );
        }
        let notice = timed(harness.next_output()).await;
        assert_eq!(
            notice["params"]["update"]["content"],
            json!({"type": "text", "text": "poke disabled"})
        );
        let control = timed(harness.next_output()).await;
        assert_eq!(control["id"], 9);
        assert_eq!(control["result"]["stopReason"], "end_turn");
        let response = timed(harness.next_output()).await;
        assert_eq!(response["id"], 1);
        assert_eq!(response["result"]["stopReason"], "end_turn");
        assert!(!session.prompt_running.load(Ordering::SeqCst));
        assert!(session.queued_poke_commands.lock().await.is_empty());
    }

    /// The started=false early return is unchanged: a mid-exchange cancel
    /// during a status exchange still lets the control complete, and the
    /// session is not poisoned for the next prompt.
    #[tokio::test]
    async fn cancel_during_status_exchange_leaves_session_usable() {
        let mut harness = Harness::new();
        let (session, mut conn) = harness.session().await;
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        conn.requests = Some(Arc::clone(&requests));

        let daemon = async {
            let Request::RuntimeCommand { .. } = conn.read().await else {
                panic!("expected a poke runtime command");
            };
            // The cancel lands while the exchange owns the prompt claim, so
            // handle_session_cancel forwards it to the daemon.
            harness
                .runtime
                .handle_session_cancel(JsonRpcMessage {
                    id: None,
                    method: Some("session/cancel".into()),
                    params: json!({"sessionId": SESSION}),
                })
                .await
                .unwrap();
            conn.serve_cancel_ack().await;
            conn.write(json!({
                "type": "runtime_command_result",
                "id": 2,
                "command": "poke",
                "data": {"started": false},
                "message": "poke is off",
            }))
            .await;
            conn
        };
        let (result, mut conn) =
            timed(async { tokio::join!(harness.poke(&session, 7, Some("status")), daemon) }).await;
        result.expect("the status exchange must complete");

        let _notification = timed(harness.next_output()).await;
        let response = timed(harness.next_output()).await;
        assert_eq!(response["id"], 7);
        assert_eq!(response["result"]["stopReason"], "end_turn");
        assert!(!session.prompt_running.load(Ordering::SeqCst));

        // The next prompt runs normally.
        let daemon = async {
            let Request::Message { id, content, .. } = conn.read().await else {
                panic!("expected the next prompt");
            };
            assert_eq!(content, "hello");
            conn.write(json!({"type": "ack", "id": id})).await;
            conn.write(json!({"type": "done", "id": id})).await;
            conn
        };
        session.prompt_running.store(true, Ordering::SeqCst);
        let (result, _conn) = timed(async {
            tokio::join!(
                harness.runtime.run_prompt(
                    json!(8),
                    Arc::clone(&session),
                    "hello".into(),
                    vec![],
                    None,
                ),
                daemon
            )
        })
        .await;
        result.expect("the next prompt must run normally");
        let response = timed(harness.next_output()).await;
        assert_eq!(response["result"]["stopReason"], "end_turn");
    }
}
