use super::jsonrpc::JSONRPC_PARSE_ERROR;
use super::session::DaemonSession;
use super::*;
use crate::protocol::{MemoryActivitySnapshot, MemoryInjectionEntry};
use std::ffi::OsString;
use std::io::Read;
#[cfg(unix)]
use std::os::fd::AsRawFd;
use std::path::Path;
use tokio::io::AsyncBufReadExt;

#[cfg(unix)]
#[tokio::test]
async fn acp_resume_forwards_saved_todo_plan() {
    use tokio::io::AsyncWriteExt;
    let (client, server) = tokio::net::UnixStream::pair().unwrap();
    let (reader, writer) = client.into_split();
    let (buffer_tx, mut buffer_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let captured = tokio::io::BufWriter::new(CaptureWriter { tx: buffer_tx });
    let daemon = tokio::spawn(async move {
        let (reader, mut writer) = server.into_split();
        let mut reader = BufReader::new(reader);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        let request: Request = serde_json::from_str(&line).unwrap();
        let Request::Subscribe { id, .. } = request else {
            panic!("expected ACP subscription");
        };
        let ack = json!({"type": "ack", "id": id});
        writer
            .write_all(format!("{ack}\n").as_bytes())
            .await
            .unwrap();
        let history = json!({
            "type": "history",
            "id": id,
            "session_id": "existing",
            "messages": [],
            "provider_name": "anthropic",
            "provider_model": "claude",
            "available_models": [],
            "reasoning_effort": null,
        });
        writer
            .write_all(format!("{history}\n").as_bytes())
            .await
            .unwrap();
        let todos = json!({
            "type": "todos",
            "session_id": "existing",
            "payload": "{\"todos\":[{\"content\":\"saved step\",\"status\":\"pending\",\"priority\":\"medium\"}]}",
            "pushes": true,
        });
        writer
            .write_all(format!("{todos}\n").as_bytes())
            .await
            .unwrap();
        let done = json!({"type": "done", "id": id});
        writer
            .write_all(format!("{done}\n").as_bytes())
            .await
            .unwrap();
    });
    let mut runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);
    runtime.stdout = Arc::new(Mutex::new(Box::new(captured) as _));
    let cwd = PathBuf::from("/acp-test");
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        runtime
            .attach_existing_session_connected("existing".into(), cwd, false, reader, writer)
            .await
    })
    .await
    .expect("ACP resume timed out");
    daemon.abort();
    result.expect("resume completes");
    let mut output = String::new();
    while let Ok(chunk) = buffer_rx.try_recv() {
        output.push_str(&String::from_utf8_lossy(&chunk));
    }
    let mut saw_plan = false;
    for line in output.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if value["method"] == "session/update"
            && value["params"]["sessionId"] == "existing"
            && value["params"]["update"]["sessionUpdate"] == "plan"
        {
            saw_plan = true;
        }
    }
    assert!(
        saw_plan,
        "saved todo snapshot must reach the client on resume"
    );
}

struct CaptureWriter {
    tx: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
}

impl tokio::io::AsyncWrite for CaptureWriter {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let _ = self.tx.send(buf.to_vec());
        std::task::Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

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

pub(super) struct AcpTestHome {
    _directory: tempfile::TempDir,
    previous_home: Option<OsString>,
    previous_runtime_dir: Option<OsString>,
    previous_socket: Option<OsString>,
}

impl AcpTestHome {
    pub(super) fn new() -> Self {
        let directory = tempfile::tempdir().expect("ACP test home");
        let previous_home = jcode_env::var_os("JCODE_HOME");
        let previous_runtime_dir = jcode_env::var_os("JCODE_RUNTIME_DIR");
        // A leaked JCODE_SOCKET would override the test runtime dir and make
        // the fake daemon bind a real session's socket.
        let previous_socket = jcode_env::var_os("JCODE_SOCKET");
        crate::env::remove_var("JCODE_SOCKET");
        crate::env::set_var("JCODE_HOME", directory.path());
        crate::env::set_var("JCODE_RUNTIME_DIR", directory.path().join("runtime"));
        Self {
            _directory: directory,
            previous_home,
            previous_runtime_dir,
            previous_socket,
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
        if let Some(previous) = &self.previous_socket {
            crate::env::set_var("JCODE_SOCKET", previous);
        } else {
            crate::env::remove_var("JCODE_SOCKET");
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
        .handle_session_fork(JsonRpcMessage::from_request_parts(
            Some(json!(1)),
            "session/fork",
            json!({"sessionId": parent_id}),
        ))
        .await
        .expect("fork should attach");

    let child_id = {
        let sessions = runtime.sessions.lock().await;
        assert_eq!(sessions.len(), 1, "fork should register one session");
        sessions.keys().next().expect("forked session").clone()
    };
    assert_ne!(child_id, parent_id);

    runtime
        .handle_session_prompt(JsonRpcMessage::from_request_parts(
            Some(json!(2)),
            "session/prompt",
            json!({
                "sessionId": child_id,
                "prompt": [{"type": "text", "text": "continue in the fork"}]
            }),
        ))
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
            "_meta": {
                "com.jcode/usage": {
                    "totalTokens": 57,
                    "inputTokens": 30,
                    "outputTokens": 5,
                    "cachedReadTokens": 10,
                    "cachedWriteTokens": 12,
                }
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
            "_meta": {
                "com.jcode/usage": {
                    "totalTokens": 12,
                    "inputTokens": 10,
                    "outputTokens": 2,
                }
            }
        })
    );
}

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
        result["agentCapabilities"]["sessionCapabilities"]["_meta"]["com.jcode/fork"].is_object(),
        "session/fork is a jcode extension advertised under the _meta capability key"
    );
}

#[test]
fn subagents_capability_requires_an_object_shape() {
    // Per the ACP v1 schema, clientCapabilities.subagents is an object
    // capability (`{}`); scalars and null are not advertisements.
    assert!(
        ClientCapabilities::from_params(&json!({
            "clientCapabilities": {"subagents": {}}
        }))
        .subagents
    );
    assert!(
        !ClientCapabilities::from_params(&json!({
            "clientCapabilities": {"subagents": true}
        }))
        .subagents
    );
    assert!(
        !ClientCapabilities::from_params(&json!({
            "clientCapabilities": {"subagents": false}
        }))
        .subagents
    );
    assert!(
        !ClientCapabilities::from_params(&json!({
            "clientCapabilities": {"subagents": null}
        }))
        .subagents
    );
    assert!(!ClientCapabilities::from_params(&json!({"clientCapabilities": {}})).subagents);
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
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard, false, false);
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
fn turn_ended_closes_abandoned_tools_as_failed() {
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard, false, false);
    mapper.map_event(ServerEvent::ToolStart {
        id: "straggler".to_string(),
        name: "bash".to_string(),
    });
    mapper.map_event(ServerEvent::ToolExec {
        id: "straggler".to_string(),
        name: "bash".to_string(),
    });
    let updates = mapper.turn_ended(true);
    assert_eq!(
        updates,
        vec![json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "straggler",
            "status": "failed",
        })]
    );
    // Completed tools are not re-closed and a second turn starts clean.
    assert!(mapper.turn_ended(true).is_empty());
}

#[test]
fn turn_ended_after_client_cancel_only_clears_buffers() {
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard, false, false);
    mapper.map_event(ServerEvent::ToolStart {
        id: "cancelled".to_string(),
        name: "bash".to_string(),
    });
    let updates = mapper.turn_ended(false);
    assert!(updates.is_empty());
    assert!(mapper.tool_inputs.is_empty());
    assert!(mapper.open_tools.is_empty());
}

#[test]
fn turn_ended_leaves_finished_tools_alone() {
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard, false, false);
    mapper.map_event(ServerEvent::ToolStart {
        id: "done".to_string(),
        name: "bash".to_string(),
    });
    mapper.map_event(ServerEvent::ToolDone {
        id: "done".to_string(),
        name: "bash".to_string(),
        output: "ok".to_string(),
        error: None,
    });
    assert!(mapper.turn_ended(true).is_empty());
}

#[test]
fn event_mapper_keeps_overlapping_tool_inputs_on_their_call() {
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard, false, false);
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
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard, false, false);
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
fn cwd_must_be_absolute_when_required() {
    let params = json!({"cwd": "relative"});
    assert!(required_cwd_from_params(&params).is_err());
    let params = json!({"cwd": "/tmp"});
    assert_eq!(
        required_cwd_from_params(&params).unwrap(),
        Path::new("/tmp")
    );
    let missing = json!({});
    assert!(required_cwd_from_params(&missing).is_err());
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
fn models_catalog_travels_under_model_option_meta() {
    let state = SessionUiState {
        provider_name: Some("deepseek".to_string()),
        model: Some("deepseek-v4-flash".to_string()),
        available_models: vec!["deepseek-v4-pro".to_string()],
        reasoning_effort: Some("high".to_string()),
    };
    let mut result = json!({"sessionId": "s1"});
    insert_session_configuration(&mut result, &state);

    assert!(result["configOptions"].is_array());
    assert!(
        result.get("models").is_none(),
        "the spec forbids custom root keys on session/new results"
    );
    let model_option = result["configOptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|option| option["id"] == "model")
        .cloned()
        .unwrap();
    let meta = &model_option["_meta"]["com.jcode/models"];
    assert_eq!(meta["currentModelId"], "deepseek-v4-flash");
    let ids: Vec<&str> = meta["availableModels"]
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

fn subagent_member(session_id: &str, status: &str) -> crate::protocol::SwarmMemberStatus {
    crate::protocol::SwarmMemberStatus {
        session_id: session_id.to_string(),
        report_back_to_session_id: Some("session1".to_string()),
        status: status.to_string(),
        task_label: Some(format!("task for {session_id}")),
        friendly_name: None,
        detail: None,
        role: None,
        is_headless: None,
        live_attachments: None,
        status_age_secs: None,
        output_tail: None,
        todo_progress: None,
        todo_items: Vec::new(),
        runtime: Default::default(),
    }
}

#[test]
fn event_mapper_emits_subagent_update_only_when_client_advertises_subagents() {
    let members = vec![subagent_member("child-1", "running")];

    let mut supported = EventMapper::new("session1".to_string(), AcpProfile::Standard, false, true);
    let updates = supported.map_event(ServerEvent::SwarmStatus {
        members: members.clone(),
    });
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0]["sessionUpdate"], "subagent_update");
    assert_eq!(updates[0]["sessionId"], "child-1");
    assert_eq!(updates[0]["state"]["state"], "running");
    assert_eq!(updates[0]["title"], "task for child-1");
    assert_eq!(
        updates[0]["capabilities"]["cancel"],
        json!({}),
        "the announcement must advertise the cancel capability"
    );
    assert!(
        supported.has_announced_subagent("child-1"),
        "announced child ids are queryable for session/cancel forwarding"
    );

    let mut unsupported =
        EventMapper::new("session1".to_string(), AcpProfile::Standard, false, false);
    let updates = unsupported.map_event(ServerEvent::SwarmStatus { members });
    assert!(
        updates.is_empty(),
        "swarm status must stay invisible without the subagents capability"
    );
}

#[test]
fn event_mapper_maps_reasoning_delta_to_agent_thought_chunk() {
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard, false, false);
    let updates = mapper.map_event(ServerEvent::ReasoningDelta {
        text: "weighing options".to_string(),
    });
    assert_eq!(
        updates,
        vec![json!({
            "sessionUpdate": "agent_thought_chunk",
            "content": {
                "type": "text",
                "text": "weighing options",
            }
        })]
    );
}

#[test]
fn event_mapper_maps_todos_to_plan_updates() {
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard, false, false);
    let payload = json!({
        "todos": [
            {"content": "write tests", "status": "completed", "priority": "high"},
            {"content": "review", "status": "in_progress", "priority": "medium"},
            {"content": "ship", "status": "pending"},
            {"content": "abandoned idea", "status": "cancelled"},
        ]
    })
    .to_string();
    let updates = mapper.map_event(ServerEvent::Todos {
        session_id: "session1".to_string(),
        payload,
        pushes: true,
    });
    assert_eq!(
        updates,
        vec![json!({
            "sessionUpdate": "plan",
            "entries": [
                {"content": "write tests", "status": "completed", "priority": "high"},
                {"content": "review", "status": "in_progress", "priority": "medium"},
                {"content": "ship", "status": "pending", "priority": "medium"},
            ]
        })]
    );
}

#[test]
fn event_mapper_todos_use_plan_update_when_plan_advertised() {
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard, false, false);
    mapper.reconfigure(AcpProfile::Standard, false, false, false, true);
    let payload = json!({
        "todos": [
            {"content": "write tests", "status": "completed", "priority": "high"},
        ]
    })
    .to_string();
    let updates = mapper.map_event(ServerEvent::Todos {
        session_id: "session1".to_string(),
        payload,
        pushes: true,
    });
    assert_eq!(
        updates,
        vec![json!({
            "sessionUpdate": "plan_update",
            "plan": {
                "type": "items",
                "planId": "jcode-todo-plan",
                "entries": [
                    {"content": "write tests", "status": "completed", "priority": "high"},
                ]
            }
        })]
    );
}

#[test]
fn stdio_mcp_servers_parse_acp_entries() {
    let params = json!({
        "mcpServers": [
            {
                "name": "acp-tck-stub",
                "command": "/usr/bin/python3",
                "args": ["stub.py", "/tmp/marker"],
                "env": [{"name": "ACP_TCK_CANARY", "value": "yes"}],
            }
        ]
    });
    let servers = stdio_mcp_servers_from_params(&params).unwrap();
    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0].0, "acp-tck-stub");
    assert_eq!(servers[0].1.command, "/usr/bin/python3");
    assert_eq!(servers[0].1.args, ["stub.py", "/tmp/marker"]);
    assert_eq!(
        servers[0].1.env.get("ACP_TCK_CANARY").map(String::as_str),
        Some("yes")
    );

    let http = json!({
        "mcpServers": [
            {"name": "remote", "type": "http", "url": "https://example.invalid"}
        ]
    });
    assert!(stdio_mcp_servers_from_params(&http).is_err());
    let missing_name = json!({"mcpServers": [{"command": "x"}]});
    assert!(stdio_mcp_servers_from_params(&missing_name).is_err());
    assert!(
        stdio_mcp_servers_from_params(&json!({}))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn event_mapper_maps_peer_user_message_to_user_chunk() {
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard, false, false);
    let updates = mapper.map_event(ServerEvent::PeerUserMessage {
        content: "peer prompt".to_string(),
    });
    assert_eq!(
        updates,
        vec![json!({
            "sessionUpdate": "user_message_chunk",
            "content": { "type": "text", "text": "peer prompt" },
        })]
    );
}

#[test]
fn background_task_notice_carries_meta() {
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard, true, false);
    mapper.reconfigure(AcpProfile::Standard, true, false, false, false);
    for (rendered_state, plain_state) in [
        ("completed", "completed"),
        ("✓ completed", "completed"),
        ("✗ failed", "failed"),
        ("↻ superseded", "superseded"),
    ] {
        let updates = mapper.map_event(ServerEvent::Notification {
            from_session: "background_task".to_string(),
            from_name: Some("background task".to_string()),
            notification_type: NotificationType::Message {
                scope: Some("background_task".to_string()),
                channel: None,
                tldr: None,
            },
            message: format!(
                "**Background task** `abc123` · `bash` · {rendered_state} · 1.2s · exit 0"
            ),
        });
        assert_eq!(updates.len(), 1);
        let meta = &updates[0]["_meta"]["com.jcode/backgroundTask"];
        assert_eq!(meta["taskId"], "abc123");
        assert_eq!(meta["state"], plain_state);
        assert_eq!(updates[0]["sessionUpdate"], "notice");
        assert_eq!(updates[0]["severity"], "info");
    }
}

#[test]
fn event_mapper_tolerates_malformed_todo_payloads() {
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard, false, false);
    for payload in ["not json at all", "{\"todos\": \"not an array\"}"] {
        let updates = mapper.map_event(ServerEvent::Todos {
            session_id: "session1".to_string(),
            payload: payload.to_string(),
            pushes: true,
        });
        assert!(
            updates.is_empty(),
            "payload `{payload}` must map to nothing"
        );
    }
}

#[test]
fn event_mapper_maps_subagent_lifecycle_states() {
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard, false, true);
    // Broadcasts are full snapshots, so keep every announced member present.
    let mut members = Vec::new();
    for (status, state, stop_reason) in [
        ("running", "running", None),
        ("streaming", "running", None),
        ("thinking", "running", None),
        ("queued", "running", None),
        ("running_stale", "unknown", None),
        ("ready", "idle", None),
        ("completed", "idle", Some("end_turn")),
        ("done", "idle", Some("end_turn")),
        ("failed", "idle", Some("error")),
        ("crashed", "idle", Some("error")),
        ("stopped", "idle", Some("cancelled")),
        ("closed", "idle", Some("cancelled")),
        ("disconnected", "idle", Some("cancelled")),
        ("hibernating", "unknown", None),
    ] {
        members.push(subagent_member(&format!("member-{status}"), status));
        let updates = mapper.map_event(ServerEvent::SwarmStatus {
            members: members.clone(),
        });
        assert_eq!(updates.len(), 1, "status `{status}` must announce once");
        assert_eq!(updates[0]["sessionId"], format!("member-{status}"));
        assert_eq!(updates[0]["state"]["state"], state, "status `{status}`");
        match stop_reason {
            Some(reason) => assert_eq!(updates[0]["state"]["stopReason"], reason),
            None => assert!(updates[0]["state"].get("stopReason").is_none()),
        }
    }

    // A repeat broadcast with an unchanged state is deduplicated.
    let same = mapper.map_event(ServerEvent::SwarmStatus {
        members: members.clone(),
    });
    assert!(same.is_empty(), "unchanged state must not re-emit");

    // A transition emits a state-only patch (no title).
    let members: Vec<_> = members
        .into_iter()
        .map(|mut member| {
            if member.session_id == "member-running" {
                member.status = "failed".to_string();
            }
            member
        })
        .collect();
    let changed = mapper.map_event(ServerEvent::SwarmStatus {
        members: members.clone(),
    });
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0]["state"]["state"], "idle");
    assert_eq!(changed[0]["state"]["stopReason"], "error");
    assert!(changed[0].get("title").is_none());
}

#[test]
fn event_mapper_clears_the_plan_when_all_todos_are_cancelled() {
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard, false, false);
    for payload in [
        "{\"todos\": []}".to_string(),
        json!({"todos": [
            {"content": "dropped", "status": "cancelled"},
        ]})
        .to_string(),
    ] {
        let updates = mapper.map_event(ServerEvent::Todos {
            session_id: "session1".to_string(),
            payload,
            pushes: true,
        });
        assert_eq!(
            updates,
            vec![json!({"sessionUpdate": "plan", "entries": []})],
            "an all-cancelled snapshot must clear the client plan"
        );
    }
}

#[test]
fn event_mapper_emits_terminal_update_once_for_a_vanished_member() {
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard, false, true);
    let updates = mapper.map_event(ServerEvent::SwarmStatus {
        members: vec![
            subagent_member("child-1", "running"),
            subagent_member("child-2", "completed"),
        ],
    });
    assert_eq!(updates.len(), 2);

    // A broadcast without child-1 but still containing child-2 GC'd child-1.
    let updates = mapper.map_event(ServerEvent::SwarmStatus {
        members: vec![subagent_member("child-2", "completed")],
    });
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0]["sessionId"], "child-1");
    assert_eq!(updates[0]["state"]["state"], "idle");
    assert_eq!(updates[0]["state"]["stopReason"], "cancelled");

    // The terminal update is emitted once; repeats stay silent.
    let updates = mapper.map_event(ServerEvent::SwarmStatus {
        members: vec![subagent_member("child-2", "completed")],
    });
    assert!(
        updates.is_empty(),
        "vanished member must not be re-announced"
    );

    // An empty snapshot never vanishes members (may precede spawn completion).
    let updates = mapper.map_event(ServerEvent::SwarmStatus {
        members: Vec::new(),
    });
    assert!(updates.is_empty());
}

#[test]
fn event_mapper_shows_nested_workers_through_the_report_back_chain() {
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard, false, true);
    let mut grandchild = subagent_member("grandchild", "running");
    grandchild.report_back_to_session_id = Some("child-1".to_string());
    let mut unrelated = subagent_member("other-swarm-member", "running");
    unrelated.report_back_to_session_id = Some("elsewhere".to_string());

    let updates = mapper.map_event(ServerEvent::SwarmStatus {
        members: vec![subagent_member("child-1", "running"), grandchild, unrelated],
    });
    let ids: Vec<&str> = updates
        .iter()
        .map(|update| update["sessionId"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["child-1", "grandchild"]);
}

#[test]
fn event_mapper_keeps_grandchildren_reachable_after_parent_leaves_broadcasts() {
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard, false, true);
    let mut grandchild = subagent_member("grandchild", "running");
    grandchild.report_back_to_session_id = Some("child-1".to_string());
    mapper.map_event(ServerEvent::SwarmStatus {
        members: vec![subagent_member("child-1", "completed"), grandchild],
    });

    // The terminal parent ages out of retention; the grandchild still
    // updates and the vanished parent needs no cancel update.
    let mut completed = subagent_member("grandchild", "completed");
    completed.report_back_to_session_id = Some("child-1".to_string());
    let updates = mapper.map_event(ServerEvent::SwarmStatus {
        members: vec![completed],
    });
    assert_eq!(
        updates.len(),
        1,
        "grandchild must stay visible without its parent"
    );
    assert_eq!(updates[0]["sessionId"], "grandchild");
    assert_eq!(updates[0]["state"]["stopReason"], "end_turn");
}

#[test]
fn event_mapper_emits_updates_for_terminal_transitions_sharing_a_coarse_state() {
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard, false, true);
    mapper.map_event(ServerEvent::SwarmStatus {
        members: vec![subagent_member("child-1", "ready")],
    });
    // ready -> stopped stays idle->idle; the cancellation must still emit.
    let updates = mapper.map_event(ServerEvent::SwarmStatus {
        members: vec![subagent_member("child-1", "stopped")],
    });
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0]["state"]["stopReason"], "cancelled");

    // completed -> failed flips only the stop reason, which must still emit.
    mapper.map_event(ServerEvent::SwarmStatus {
        members: vec![subagent_member("child-1", "completed")],
    });
    let updates = mapper.map_event(ServerEvent::SwarmStatus {
        members: vec![subagent_member("child-1", "failed")],
    });
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0]["state"]["stopReason"], "error");
}

#[test]
fn event_mapper_maps_legacy_todo_status_synonyms() {
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard, false, false);
    let payload = json!({
        "todos": [
            {"content": "shipped", "status": "done"},
            {"content": "ongoing", "status": "in progress"},
            {"content": "later", "status": "Finished"},
        ]
    })
    .to_string();
    let updates = mapper.map_event(ServerEvent::Todos {
        session_id: "session1".to_string(),
        payload,
        pushes: true,
    });
    let entries = updates[0]["entries"].as_array().unwrap();
    let statuses: Vec<&str> = entries
        .iter()
        .map(|entry| entry["status"].as_str().unwrap())
        .collect();
    assert_eq!(statuses, ["completed", "in_progress", "completed"]);
}

#[test]
fn event_mapper_forgets_tool_input_after_tool_done() {
    let mut mapper = EventMapper::new("session1".to_string(), AcpProfile::Standard, false, false);
    mapper.map_event(ServerEvent::ToolStart {
        id: "tool1".to_string(),
        name: "bash".to_string(),
    });
    mapper.map_event(ServerEvent::ToolInput {
        id: Some("tool1".to_string()),
        delta: "{\"command\":\"true\"}".to_string(),
    });
    let updates = mapper.map_event(ServerEvent::ToolDone {
        id: "tool1".to_string(),
        name: "bash".to_string(),
        output: "ok".to_string(),
        error: None,
    });
    // The done update still carries the input, then the buffer is dropped.
    assert_eq!(updates[0]["rawInput"]["command"], "true");
    assert!(mapper.tool_inputs.is_empty());
    let updates = mapper.map_event(ServerEvent::ToolDone {
        id: "tool1".to_string(),
        name: "bash".to_string(),
        output: "again".to_string(),
        error: None,
    });
    assert!(updates[0].get("rawInput").is_none());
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

#[test]
fn memory_injected_notices_enabled_emits_notice() {
    let mut mapper = EventMapper::new("s".into(), AcpProfile::Standard, true, false);
    let updates = mapper.map_event(ServerEvent::MemoryInjected {
        count: 3,
        prompt: "p".into(),
        display_prompt: None,
        prompt_chars: 120,
        computed_age_ms: 50,
        entries: None,
    });
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0]["sessionUpdate"], "notice");
    assert_eq!(updates[0]["severity"], "info");
    assert_eq!(updates[0]["title"], "Memory injected");
    assert!(updates[0]["description"].as_str().unwrap().contains("3"));
    let meta = &updates[0]["_meta"]["com.jcode/memoryInjection"];
    assert_eq!(meta["count"], 3);
    assert_eq!(meta["prompt"], "p");
    assert_eq!(meta["prompt_chars"], 120);
    assert_eq!(meta["computed_age_ms"], 50);
    assert_eq!(meta["entries"].as_array().unwrap().len(), 0);
    // No custom keys at the update root beyond the standard fields and _meta.
    let root = updates[0].as_object().unwrap();
    for key in root.keys() {
        assert!(
            matches!(
                key.as_str(),
                "sessionUpdate" | "severity" | "title" | "description" | "_meta"
            ),
            "unexpected root key {key}"
        );
    }
}

#[test]
fn memory_injected_notice_meta_carries_entry_scopes() {
    let mut mapper = EventMapper::new("s".into(), AcpProfile::Standard, true, false);
    let updates = mapper.map_event(ServerEvent::MemoryInjected {
        count: 2,
        prompt: "p".into(),
        display_prompt: None,
        prompt_chars: 10,
        computed_age_ms: 1,
        entries: Some(vec![
            MemoryInjectionEntry {
                id: "mem-1".into(),
                scope: "project".into(),
            },
            MemoryInjectionEntry {
                id: "mem-2".into(),
                scope: "global".into(),
            },
        ]),
    });
    assert_eq!(updates.len(), 1);
    let entries = updates[0]["_meta"]["com.jcode/memoryInjection"]["entries"]
        .as_array()
        .unwrap();
    assert_eq!(entries[0]["id"], "mem-1");
    assert_eq!(entries[0]["scope"], "project");
    assert_eq!(entries[1]["id"], "mem-2");
    assert_eq!(entries[1]["scope"], "global");
}

#[test]
fn kv_cache_miss_emits_notice_with_meta() {
    let mut mapper = EventMapper::new("s".into(), AcpProfile::Standard, true, false);
    let updates = mapper.map_event(ServerEvent::KvCacheMiss {
        reason: "tools_changed".into(),
        harness_caused: true,
        missed_tokens: 500,
        expected_tokens: 900,
        read_tokens: 400,
        documented_cause: Some("tool list changed".into()),
        message: "KV cache missed 500 tokens".into(),
    });
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0]["sessionUpdate"], "notice");
    assert_eq!(updates[0]["severity"], "info");
    assert_eq!(updates[0]["title"], "KV cache miss");
    assert_eq!(updates[0]["description"], "KV cache missed 500 tokens");
    let meta = &updates[0]["_meta"]["com.jcode/kvCacheMiss"];
    assert_eq!(meta["reason"], "tools_changed");
    assert_eq!(meta["harness_caused"], true);
    assert_eq!(meta["missed_tokens"], 500);
    assert_eq!(meta["expected_tokens"], 900);
    assert_eq!(meta["read_tokens"], 400);
    assert_eq!(meta["documented_cause"], "tool list changed");
    let root = updates[0].as_object().unwrap();
    for key in root.keys() {
        assert!(
            matches!(
                key.as_str(),
                "sessionUpdate" | "severity" | "title" | "description" | "_meta"
            ),
            "unexpected root key {key}"
        );
    }
}

#[test]
fn memory_injected_notices_disabled_falls_back_to_chunk() {
    let mut mapper = EventMapper::new("s".into(), AcpProfile::Standard, false, false);
    let updates = mapper.map_event(ServerEvent::MemoryInjected {
        count: 2,
        prompt: String::new(),
        display_prompt: None,
        prompt_chars: 40,
        computed_age_ms: 10,
        entries: None,
    });
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0]["sessionUpdate"], "agent_message_chunk");
    let text = updates[0]["content"]["text"].as_str().unwrap();
    assert!(text.contains("memory injected"));
}

fn memory_activity(state: MemoryStateSnapshot) -> ServerEvent {
    ServerEvent::MemoryActivity {
        activity: MemoryActivitySnapshot {
            state,
            state_age_ms: 0,
            pipeline: None,
        },
    }
}

fn notification_event(scope: Option<&str>, message: &str) -> ServerEvent {
    ServerEvent::Notification {
        from_session: "background_task".to_string(),
        from_name: Some("worker".to_string()),
        notification_type: crate::protocol::NotificationType::Message {
            scope: scope.map(str::to_string),
            channel: None,
            tldr: None,
        },
        message: message.to_string(),
    }
}

#[test]
fn notification_notice_drops_heading_repeated_in_title() {
    let mut mapper = EventMapper::new("s".into(), AcpProfile::Standard, true, false);
    let message = "**Background task** `abc123` · `bash` · ✓ completed · 12.5s · exit 0\n\n```text\nCompiling...\n```\n\n_Full output:_ `bg action=\"output\" task_id=\"abc123\"`";
    let updates = mapper.map_event(notification_event(Some("background_task"), message));
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0]["sessionUpdate"], "notice");
    assert_eq!(updates[0]["severity"], "info");
    assert_eq!(updates[0]["title"], "Background task");
    let description = updates[0]["description"].as_str().unwrap();
    assert!(!description.contains("**Background task**"));
    assert!(description.starts_with("abc123 · bash"));
    assert!(description.contains("Compiling..."));
    assert!(description.contains("Full output:"));
    assert!(description.contains("bg action=\"output\" task_id=\"abc123\""));
    assert!(!description.contains("_Full output:_"));
    assert!(!description.contains("**"));
    assert!(!description.contains('`'));
    assert!(!description.contains("```"));
}

#[test]
fn notification_notice_keeps_headings_with_extra_detail() {
    let mut mapper = EventMapper::new("s".into(), AcpProfile::Standard, true, false);
    let stalled = "**Background task stalled** `abc` · `bash` · no output for 30s\n\n_No output captured yet._";
    let updates = mapper.map_event(notification_event(Some("background_task"), stalled));
    let description = updates[0]["description"].as_str().unwrap();
    assert!(description.contains("Background task stalled"));
    assert!(!description.contains("**"));

    let updates = mapper.map_event(notification_event(
        Some("background_task"),
        "**Background task**",
    ));
    assert_eq!(updates[0]["description"], "Background task");
}

#[test]
fn notification_notice_completed_task_preview_is_plain() {
    let mut mapper = EventMapper::new("s".into(), AcpProfile::Standard, true, false);
    let message = "**Background task**\n\n```text\nstep one done\nstep two done\n```\n\n_Full output:_ `bg action=\"output\" task_id=\"abc123\"`";
    let updates = mapper.map_event(notification_event(Some("background_task"), message));
    let description = updates[0]["description"].as_str().unwrap();
    assert!(!description.contains("```"));
    assert!(!description.contains("**"));
    assert!(!description.contains("_Full output:_"));
    assert!(!description.contains('`'));
    assert!(description.contains("step one done"));
    assert!(description.contains("step two done"));
    assert!(description.contains("Full output:"));
    assert!(description.contains("bg action=\"output\" task_id=\"abc123\""));
}

#[test]
fn notification_notice_strips_links_and_single_asterisk_emphasis() {
    let mut mapper = EventMapper::new("s".into(), AcpProfile::Standard, true, false);
    let message = "**Background task** `abc123` · rerouted *temporarily*, see [run log](https://example.com/logs)";
    let updates = mapper.map_event(notification_event(Some("background_task"), message));
    let description = updates[0]["description"].as_str().unwrap();
    assert!(description.contains("abc123 · rerouted temporarily, see run log"));
    assert!(!description.contains('*'));
    assert!(!description.contains('['));
    assert!(!description.contains("https://"));
}

#[test]
fn notification_notice_strips_paired_underscores_fully() {
    let mut mapper = EventMapper::new("s".into(), AcpProfile::Standard, true, false);
    let updates = mapper.map_event(notification_event(
        Some("background_task"),
        "_temporarily_ rerouted",
    ));
    assert_eq!(updates[0]["description"], "temporarily rerouted");
}

#[test]
fn notification_notice_keeps_inline_code_content_verbatim() {
    let mut mapper = EventMapper::new("s".into(), AcpProfile::Standard, true, false);
    let updates = mapper.map_event(notification_event(
        Some("background_task"),
        "cleaned logs: `rm *.log` in _tmp_",
    ));
    let description = updates[0]["description"].as_str().unwrap();
    assert_eq!(description, "cleaned logs: rm *.log in tmp");
    assert!(!description.contains('`'));
    assert!(!description.contains('_'));
}

#[test]
fn notification_dedupes_repeats_and_falls_back_when_notices_disabled() {
    let mut mapper = EventMapper::new("s".into(), AcpProfile::Standard, true, false);
    assert_eq!(
        mapper
            .map_event(notification_event(Some("background_activity"), "working"))
            .len(),
        1
    );
    assert!(
        mapper
            .map_event(notification_event(Some("background_activity"), "working"))
            .is_empty()
    );
    let from_name = mapper.map_event(notification_event(None, "hello"));
    assert_eq!(from_name[0]["title"], "worker");

    let mut fallback = EventMapper::new("s".into(), AcpProfile::Standard, false, false);
    let updates = fallback.map_event(notification_event(Some("background_task"), "progress"));
    assert_eq!(updates[0]["sessionUpdate"], "agent_message_chunk");
    assert!(
        updates[0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("[Jcode:")
    );
}

#[test]
fn notification_dedupe_distinguishes_senders_and_types() {
    fn named_notification(from: &str, scope: Option<&str>, message: &str) -> ServerEvent {
        ServerEvent::Notification {
            from_session: "background_task".to_string(),
            from_name: Some(from.to_string()),
            notification_type: crate::protocol::NotificationType::Message {
                scope: scope.map(str::to_string),
                channel: None,
                tldr: None,
            },
            message: message.to_string(),
        }
    }

    let mut mapper = EventMapper::new("s".into(), AcpProfile::Standard, true, false);
    // Same message from two different senders: both notify.
    mapper.map_event(named_notification(
        "worker",
        Some("background_activity"),
        "done",
    ));
    let second = mapper.map_event(named_notification(
        "other",
        Some("background_activity"),
        "done",
    ));
    assert_eq!(second.len(), 1);

    // Same sender and message but a different scope: both notify.
    mapper.map_event(named_notification(
        "worker",
        Some("background_activity"),
        "progress",
    ));
    let task = mapper.map_event(named_notification(
        "worker",
        Some("background_task"),
        "progress",
    ));
    assert_eq!(task.len(), 1);
}

#[test]
fn memory_activity_dedupes_repeated_state() {
    let mut mapper = EventMapper::new("s".into(), AcpProfile::Standard, true, false);
    let first = mapper.map_event(memory_activity(MemoryStateSnapshot::Extracting {
        reason: "turn end".into(),
    }));
    assert_eq!(first[0]["sessionUpdate"], "notice");
    assert!(
        mapper
            .map_event(memory_activity(MemoryStateSnapshot::Extracting {
                reason: "turn end".into(),
            }))
            .is_empty()
    );
    let idle = mapper.map_event(memory_activity(MemoryStateSnapshot::Idle));
    assert_eq!(idle[0]["sessionUpdate"], "notice");
    assert_eq!(idle[0]["description"], "idle");
}

#[test]
fn memory_activity_fallback_only_for_long_running_states() {
    let mut mapper = EventMapper::new("s".into(), AcpProfile::Standard, false, false);
    let extracting = mapper.map_event(memory_activity(MemoryStateSnapshot::Extracting {
        reason: "turn end".into(),
    }));
    assert_eq!(extracting[0]["sessionUpdate"], "agent_message_chunk");
    assert!(
        mapper
            .map_event(memory_activity(MemoryStateSnapshot::Idle))
            .is_empty()
    );
}

#[test]
fn client_capabilities_notices_parsing() {
    assert!(
        ClientCapabilities::from_params(&json!(
            {"clientCapabilities": {"session": {"notices": {}}}}
        ))
        .notices
    );
    assert!(
        !ClientCapabilities::from_params(&json!(
            {"clientCapabilities": {"session": {"notices": null}}}
        ))
        .notices
    );
    assert!(
        !ClientCapabilities::from_params(&json!(
            {"clientCapabilities": {"session": {"notices": true}}}
        ))
        .notices
    );
    assert!(
        !ClientCapabilities::from_params(&json!(
            {"clientCapabilities": {"session": {}}}
        ))
        .notices
    );
    assert!(!ClientCapabilities::from_params(&json!({})).notices);
}

pub(super) fn turn_envelope(event: ServerEvent) -> ServerEvent {
    use crate::protocol::TurnIdentity;
    ServerEvent::TurnEvent {
        identity: TurnIdentity {
            runtime_generation: "runtime-test".into(),
            turn_id: 7,
        },
        event: Box::new(event),
    }
}

#[test]
fn mapper_preserves_explicit_wrapped_text_and_tool_events() {
    for event in [
        ServerEvent::TextDelta {
            text: "hello".into(),
        },
        ServerEvent::ToolStart {
            id: "tool-1".into(),
            name: "read".into(),
        },
    ] {
        let plain = EventMapper::new("session".into(), AcpProfile::Standard, false, false)
            .map_event(event.clone());
        let wrapped = EventMapper::new("session".into(), AcpProfile::Standard, false, false)
            .map_event(turn_envelope(turn_envelope(event)));
        assert!(!plain.is_empty());
        assert_eq!(wrapped, plain);
    }
}

#[tokio::test]
async fn reader_unwraps_terminal_events_before_request_waiters() {
    let (client, peer) = crate::transport::stream_pair().unwrap();
    let (reader, writer) = client.into_split();
    let session =
        DaemonSession::new("session".into(), reader, writer, 1).configure_mapper_for_tests(false);
    let (_, mut peer_writer) = peer.into_split();
    let event = turn_envelope(turn_envelope(ServerEvent::Done { id: 42 }));
    let mut json = serde_json::to_string(&event).unwrap();
    json.push('\n');
    peer_writer.write_all(json.as_bytes()).await.unwrap();
    let runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Jcode, None, None);
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        runtime.wait_for_done(&session, 42),
    )
    .await
    .expect("wrapped Done must terminate request waiter")
    .unwrap();
}

// Both fd-swapping tests redirect fd 1; the lock keeps them off each other's
// stdout while cargo runs tests in parallel threads.
pub(super) static STDOUT_SWAP_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(unix)]
#[tokio::test]
async fn wait_loops_reemit_notice_after_unrelated_event() {
    let (client, peer) = crate::transport::stream_pair().unwrap();
    let (reader, writer) = client.into_split();
    let session =
        DaemonSession::new("session".into(), reader, writer, 1).configure_mapper_for_tests(true);
    let (_, mut peer_writer) = peer.into_split();

    let feed = |event: ServerEvent| {
        let mut json = serde_json::to_string(&turn_envelope(event)).unwrap();
        json.push('\n');
        json
    };
    let notification = ServerEvent::Notification {
        from_session: "bg".to_string(),
        from_name: None,
        notification_type: crate::protocol::NotificationType::Message {
            scope: Some("background_task".to_string()),
            channel: None,
            tldr: None,
        },
        message: "task finished".to_string(),
    };
    peer_writer
        .write_all(feed(notification.clone()).as_bytes())
        .await
        .unwrap();
    // Any non-notification event ends the repeat chain.
    peer_writer
        .write_all(feed(ServerEvent::Done { id: 7 }).as_bytes())
        .await
        .unwrap();
    peer_writer
        .write_all(feed(notification).as_bytes())
        .await
        .unwrap();
    peer_writer
        .write_all(feed(ServerEvent::Done { id: 42 }).as_bytes())
        .await
        .unwrap();

    let runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Jcode, None, None);
    let (stdout_reader, stdout_writer) = jcode_sys::pipe().unwrap();
    {
        let _guard = STDOUT_SWAP_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let saved = jcode_sys::dup_stdout().unwrap();
        // SAFETY: fd 1 is our process's own stdout; the saved duplicate keeps
        // it reachable after the test swaps it back.
        jcode_sys::dup2_raw(stdout_writer.as_raw_fd(), 1).unwrap();
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            runtime.wait_for_done(&session, 42),
        )
        .await
        .expect("Done must terminate request waiter");
        // SAFETY: fd 1 is the pipe's write end installed above; restore the
        // original stdout regardless of the wait outcome.
        jcode_sys::dup2_raw(saved.as_raw_fd(), 1).unwrap();
        outcome.unwrap();
    }

    drop(stdout_writer);
    let mut emitted = String::new();
    std::fs::File::from(stdout_reader)
        .read_to_string(&mut emitted)
        .unwrap();
    let notices = emitted
        .lines()
        .filter(|l| l.contains("\"sessionUpdate\":\"notice\""))
        .count();
    assert_eq!(notices, 2, "second identical notice must not be deduped");
}

#[cfg(unix)]
#[tokio::test]
async fn wait_loops_forward_notifications_instead_of_dropping() {
    let (client, peer) = crate::transport::stream_pair().unwrap();
    let (reader, writer) = client.into_split();
    let session =
        DaemonSession::new("session".into(), reader, writer, 1).configure_mapper_for_tests(true);
    let (_, mut peer_writer) = peer.into_split();

    let feed = |event: ServerEvent| {
        let mut json = serde_json::to_string(&turn_envelope(event)).unwrap();
        json.push('\n');
        json
    };
    let notification = ServerEvent::Notification {
        from_session: "bg".to_string(),
        from_name: Some("worker".to_string()),
        notification_type: crate::protocol::NotificationType::Message {
            scope: Some("background_task".to_string()),
            channel: None,
            tldr: None,
        },
        message: "task finished".to_string(),
    };
    peer_writer
        .write_all(feed(notification).as_bytes())
        .await
        .unwrap();
    peer_writer
        .write_all(feed(ServerEvent::Done { id: 42 }).as_bytes())
        .await
        .unwrap();

    let runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Jcode, None, None);
    let (stdout_reader, stdout_writer) = jcode_sys::pipe().unwrap();
    {
        let _guard = STDOUT_SWAP_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let saved = jcode_sys::dup_stdout().unwrap();
        // SAFETY: fd 1 is our process's own stdout; the saved duplicate keeps
        // it reachable after the test swaps it back.
        jcode_sys::dup2_raw(stdout_writer.as_raw_fd(), 1).unwrap();
        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            runtime.wait_for_done(&session, 42),
        )
        .await
        .expect("Done must terminate request waiter");
        // SAFETY: fd 1 is the pipe's write end installed above; restore the
        // original stdout regardless of the wait outcome.
        jcode_sys::dup2_raw(saved.as_raw_fd(), 1).unwrap();
        outcome.unwrap();
    }

    // The mapper's dedupe memory was reset by the trailing Done event.
    let mapper = session.mapper.lock().expect("notice mapper poisoned");
    assert!(mapper.last_notification.is_none());

    drop(stdout_writer);
    let mut emitted = String::new();
    std::fs::File::from(stdout_reader)
        .read_to_string(&mut emitted)
        .unwrap();
    let line = emitted
        .lines()
        .find(|l| l.contains("\"session/update\""))
        .expect("notice forwarded as session/update");
    let value: serde_json::Value = serde_json::from_str(line).unwrap();
    assert_eq!(value["method"], "session/update");
    assert_eq!(value["params"]["sessionId"], "session");
    assert_eq!(value["params"]["update"]["sessionUpdate"], "notice");
}

pub(super) fn save_session_with_working_dir(id: &str, title: Option<&str>, working_dir: &str) {
    let mut session =
        crate::session::Session::create_with_id(id.into(), None, title.map(str::to_string));
    session.working_dir = Some(working_dir.to_string());
    session.save_prepared().expect("save session");
}

#[test]
fn session_list_returns_persisted_sessions_newest_first() {
    let _guard = crate::storage::lock_test_env();
    let _home = AcpTestHome::new();
    save_session_with_working_dir("session_list_older", Some("older title"), "/tmp");
    std::thread::sleep(std::time::Duration::from_millis(10));
    save_session_with_working_dir("session_list_newer", Some("newer title"), "/tmp");

    let result = session_list::session_list_result(&json!({})).expect("session/list result");
    let sessions = result["sessions"].as_array().expect("sessions");
    assert!(
        sessions.len() >= 2,
        "session/list should include both persisted sessions"
    );
    let ids: Vec<&str> = sessions
        .iter()
        .map(|session| session["sessionId"].as_str().expect("sessionId"))
        .collect();
    assert!(
        ids.iter().position(|id| *id == "session_list_newer")
            < ids.iter().position(|id| *id == "session_list_older"),
        "sessions must be ordered newest first"
    );
    let first = sessions
        .iter()
        .find(|session| session["sessionId"] == "session_list_newer")
        .expect("newer session info");
    assert_eq!(first["cwd"], "/tmp");
    assert_eq!(first["title"], "newer title");
    assert!(
        first["updatedAt"]
            .as_str()
            .is_some_and(|value| value.contains('T')),
        "updatedAt must be ISO 8601"
    );
    assert!(result["nextCursor"].is_null());
}

#[test]
fn session_list_filters_by_cwd() {
    let _guard = crate::storage::lock_test_env();
    let _home = AcpTestHome::new();
    let match_dir = tempfile::tempdir().expect("cwd filter match dir");
    let working_dir = match_dir
        .path()
        .canonicalize()
        .expect("canonical working dir");
    let working_dir = working_dir.to_str().expect("utf-8 working dir");
    save_session_with_working_dir("session_list_cwd_match", None, working_dir);
    // A dir with no sessions also exercises the empty branch of the filter.
    let no_match = std::path::Path::new(working_dir).join("acp-no-sessions-here");
    let no_match = no_match.to_str().expect("utf-8 no-match dir");
    save_session_with_working_dir("session_list_cwd_other", None, no_match);

    let result = session_list::session_list_result(&json!({ "cwd": working_dir }))
        .expect("session/list result");
    let sessions = result["sessions"].as_array().expect("sessions");
    assert_eq!(
        sessions.len(),
        1,
        "cwd filter must keep only matching sessions"
    );
    assert_eq!(sessions[0]["sessionId"], "session_list_cwd_match");
    assert_eq!(sessions[0]["cwd"], working_dir);
    assert!(
        sessions[0]["updatedAt"]
            .as_str()
            .is_some_and(|value| value.contains('T')),
        "updatedAt must be ISO 8601"
    );

    let result = session_list::session_list_result(&json!({ "cwd": no_match }))
        .expect("session/list result");
    let sessions = result["sessions"].as_array().expect("sessions");
    assert_eq!(
        sessions.len(),
        1,
        "the session saved under the other dir must still be its only match"
    );
    assert_eq!(sessions[0]["sessionId"], "session_list_cwd_other");

    let empty = std::path::Path::new(working_dir).join("acp-empty-dir");
    let result = session_list::session_list_result(&json!({
        "cwd": empty.to_str().expect("utf-8 empty dir")
    }))
    .expect("session/list result");
    assert!(
        result["sessions"].as_array().is_some_and(Vec::is_empty),
        "no matches must return an empty sessions array"
    );
}

#[test]
fn session_list_finds_large_unindexed_snapshots() {
    let _guard = crate::storage::lock_test_env();
    let _home = AcpTestHome::new();
    let working_dir = tempfile::tempdir()
        .expect("large snapshot dir")
        .path()
        .canonicalize()
        .expect("canonical working dir");
    let working_dir = working_dir.to_str().expect("utf-8 working dir").to_string();
    let mut session =
        crate::session::Session::create_with_id("session_list_large".into(), None, None);
    session.working_dir = Some(working_dir.clone());
    session.save_prepared().expect("save large session");
    // Bulk data must live before working_dir in the serialized snapshot,
    // past any bounded head window, so the scan has to skip it instead of
    // missing the header fields.
    let snapshot_path = crate::storage::jcode_dir()
        .expect("home dir")
        .join("sessions")
        .join("session_list_large.json");
    let snapshot = std::fs::read_to_string(&snapshot_path).expect("saved snapshot");
    let filler = "x".repeat(256 * 1024);
    let snapshot = snapshot.replace(
        "\"messages\":[",
        &format!("\"messages\":[{{\"id\":\"m1\",\"role\":\"user\",\"content\":\"{filler}\"}},"),
    );
    assert!(
        snapshot.len() > 256 * 1024,
        "injected message payload must exceed the old head window"
    );
    std::fs::write(&snapshot_path, snapshot).expect("rewrite large snapshot");

    let result = session_list::session_list_result(&json!({ "cwd": working_dir }))
        .expect("session/list result");
    let sessions = result["sessions"].as_array().expect("sessions");
    assert_eq!(
        sessions.len(),
        1,
        "cwd filter must find the large unindexed session"
    );
    assert_eq!(sessions[0]["sessionId"], "session_list_large");
}

#[test]
fn session_list_survives_broken_recent_index() {
    let _guard = crate::storage::lock_test_env();
    let _home = AcpTestHome::new();
    let working_dir = tempfile::tempdir()
        .expect("broken index dir")
        .path()
        .canonicalize()
        .expect("canonical working dir");
    let working_dir = working_dir.to_str().expect("utf-8 working dir").to_string();
    save_session_with_working_dir("session_list_indexed", None, &working_dir);
    // Corrupt the sqlite index: a read failure must degrade to the snapshot
    // scan, not fail the whole request.
    let index_path = crate::storage::jcode_dir()
        .expect("home dir")
        .join("session-metadata-v1.sqlite3");
    std::fs::write(&index_path, b"not a sqlite file").expect("corrupt index");

    let result = session_list::session_list_result(&json!({ "cwd": working_dir }))
        .expect("session/list result");
    assert_eq!(
        result["sessions"].as_array().expect("sessions").len(),
        1,
        "scan must find the session despite the unreadable index"
    );
}

#[test]
fn session_list_ignores_nested_working_dir_keys() {
    let _guard = crate::storage::lock_test_env();
    let _home = AcpTestHome::new();
    let outer = tempfile::tempdir()
        .expect("outer dir")
        .path()
        .canonicalize()
        .expect("canonical outer dir");
    let outer = outer.to_str().expect("utf-8 outer dir").to_string();
    let other = tempfile::tempdir()
        .expect("other dir")
        .path()
        .canonicalize()
        .expect("canonical other dir");
    let other = other.to_str().expect("utf-8 other dir").to_string();
    // A session_search tool call serialized inside the transcript carries a
    // nested "working_dir" belonging to another directory; the scan must
    // read the top-level field, not the first matching key in the file.
    let snapshot = serde_json::json!({
        "id": "session_list_nested",
        "messages": [
            {
                "role": "user",
                "content": "search",
                "tool_calls": [{
                    "name": "session_search",
                    "arguments": { "working_dir": other }
                }]
            }
        ],
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-01T00:00:00Z",
        "working_dir": outer,
    });
    let session_path = crate::storage::jcode_dir()
        .expect("home dir")
        .join("sessions")
        .join("session_list_nested.json");
    std::fs::create_dir_all(session_path.parent().expect("sessions dir"))
        .expect("create sessions dir");
    std::fs::write(
        &session_path,
        serde_json::to_vec(&snapshot).expect("snapshot json"),
    )
    .expect("write snapshot");

    let result =
        session_list::session_list_result(&json!({ "cwd": outer })).expect("session/list result");
    let sessions = result["sessions"].as_array().expect("sessions");
    assert_eq!(
        sessions.len(),
        1,
        "nested working_dir keys must not attribute the session to another dir"
    );
    assert_eq!(sessions[0]["sessionId"], "session_list_nested");
}

#[test]
fn session_list_rejects_invalid_cursor() {
    let _guard = crate::storage::lock_test_env();
    let _home = AcpTestHome::new();

    let error = session_list::session_list_result(&json!({ "cursor": "not-a-cursor" }))
        .expect_err("invalid cursor must be rejected");
    assert!(
        error.to_string().contains("invalid session/list cursor"),
        "cursor error should explain the problem"
    );
}

#[test]
fn session_list_paginates_with_next_cursor() {
    let _guard = crate::storage::lock_test_env();
    let _home = AcpTestHome::new();
    for index in 0..(session_list::PAGE_SIZE + 2) {
        save_session_with_working_dir(&format!("session_list_page_{index}"), None, "/tmp");
    }

    let first = session_list::session_list_result(&json!({})).expect("first session/list result");
    let first_page = first["sessions"].as_array().expect("sessions");
    assert_eq!(first_page.len(), session_list::PAGE_SIZE);
    let next_cursor = first["nextCursor"].as_str().expect("nextCursor");

    let second = session_list::session_list_result(&json!({ "cursor": next_cursor }))
        .expect("second session/list result");
    let second_page = second["sessions"].as_array().expect("sessions");
    assert_eq!(second_page.len(), 2);
    assert!(
        !second_page
            .iter()
            .any(|session| first_page.contains(session)),
        "pages must not overlap"
    );
    assert!(second["nextCursor"].is_null());
}

#[test]
fn session_list_empty_store_returns_empty_array() {
    let _guard = crate::storage::lock_test_env();
    let _home = AcpTestHome::new();

    let result = session_list::session_list_result(&json!({})).expect("session/list result");
    assert!(
        result["sessions"].as_array().is_some_and(Vec::is_empty),
        "empty store must return an empty sessions array"
    );
}

#[test]
fn session_list_keeps_forked_conversations_but_hides_debug_children() {
    let _guard = crate::storage::lock_test_env();
    let _home = AcpTestHome::new();
    // A user fork (`session/fork`) copies a saved parent: it carries a
    // parent_id and must stay loadable, so the snapshot scan must not treat
    // a parent link as an internal marker.
    let mut fork = crate::session::Session::create_with_id(
        "session_list_fork".into(),
        Some("session_list_parent".into()),
        None,
    );
    fork.working_dir = Some("/tmp".to_string());
    fork.save_prepared().expect("save fork");
    // Debug/test children stay hidden: is_debug is the authoritative flag for
    // non-worker snapshots the scan can detect on its own.
    let mut debug_child = crate::session::Session::create_with_id(
        "session_list_debug_child".into(),
        Some("session_list_parent".into()),
        None,
    );
    debug_child.working_dir = Some("/tmp".to_string());
    debug_child.set_debug(true);
    debug_child.save_prepared().expect("save debug child");

    let result = session_list::session_list_result(&json!({})).expect("session/list result");
    let sessions = result["sessions"].as_array().expect("sessions");
    let ids: Vec<&str> = sessions
        .iter()
        .map(|session| session["sessionId"].as_str().expect("sessionId"))
        .collect();
    assert!(
        ids.contains(&"session_list_fork"),
        "user-created forks must stay listed"
    );
    assert!(
        !ids.contains(&"session_list_debug_child"),
        "debug children must stay hidden from session/list"
    );
}

#[test]
fn session_list_hides_indexed_debug_sessions_after_close() {
    let _guard = crate::storage::lock_test_env();
    let _home = AcpTestHome::new();
    // A closed debug session keeps is_debug in its snapshot but loses the
    // runtime internal-pids marker, so only its indexed is_debug flag can
    // keep it out of session/list once the index row survives the close.
    let mut debug =
        crate::session::Session::create_with_id("session_list_closed_debug".into(), None, None);
    debug.working_dir = Some("/tmp".to_string());
    debug.set_debug(true);
    debug.save_prepared().expect("save debug session");
    let mut normal =
        crate::session::Session::create_with_id("session_list_closed_normal".into(), None, None);
    normal.working_dir = Some("/tmp".to_string());
    normal.save_prepared().expect("save normal session");

    let indexed_debug = crate::recent_session_index::recent(usize::MAX)
        .expect("recent index")
        .into_iter()
        .find(|entry| entry.session_id == "session_list_closed_debug")
        .expect("debug session indexed");
    assert!(
        indexed_debug.is_debug,
        "is_debug must land in the recent-session index"
    );
    crate::storage::unregister_active_pid("session_list_closed_debug");

    let result = session_list::session_list_result(&json!({})).expect("session/list result");
    let sessions = result["sessions"].as_array().expect("sessions");
    let ids: Vec<&str> = sessions
        .iter()
        .map(|session| session["sessionId"].as_str().expect("sessionId"))
        .collect();
    assert!(
        !ids.contains(&"session_list_closed_debug"),
        "closed debug sessions must stay hidden from session/list"
    );
    assert!(
        ids.contains(&"session_list_closed_normal"),
        "normal sessions must still list"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn notification_notices_client_defers_only_history_events() {
    let (client, peer) = crate::transport::stream_pair().unwrap();
    let (reader, writer) = client.into_split();
    let session =
        DaemonSession::new("session".into(), reader, writer, 1).configure_mapper_for_tests(true);
    let (_, mut peer_writer) = peer.into_split();

    let notification = ServerEvent::Notification {
        from_session: "bg".to_string(),
        from_name: None,
        notification_type: crate::protocol::NotificationType::Message {
            scope: Some("background_task".to_string()),
            channel: None,
            tldr: None,
        },
        message: "task finished".to_string(),
    };
    let mut json = serde_json::to_string(&turn_envelope(notification)).unwrap();
    json.push('\n');
    peer_writer.write_all(json.as_bytes()).await.unwrap();
    let text = ServerEvent::TextDelta {
        text: "conversation".to_string(),
    };
    let mut json = serde_json::to_string(&turn_envelope(text)).unwrap();
    json.push('\n');
    peer_writer.write_all(json.as_bytes()).await.unwrap();

    // Split the pumped events the way drain_idle_sessions does: history
    // events defer, notices map to session/update/notice updates. Events the
    // drain would forward immediately are recorded as forwarded.
    let mut forwarded: Vec<ServerEvent> = Vec::new();
    let mut deferred_seen = false;
    for _ in 0..50 {
        while let Some(event) = session.try_read_event() {
            if session.event_carries_history(&event) {
                session
                    .deferred_history
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(event);
            } else {
                forwarded.push(event);
            }
        }
        if session
            .deferred_history
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
            == 1
        {
            deferred_seen = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        deferred_seen,
        "text deltas must be deferred while idle, exactly one"
    );
    // A notices-capable client's notifications do not carry history: they
    // are forwarded immediately instead of queueing behind the next prompt.
    assert_eq!(forwarded.len(), 1, "exactly one forwarded event");
    assert!(
        matches!(forwarded[0], ServerEvent::Notification { .. }),
        "notices-capable notifications must be forwarded, not deferred"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn notification_no_notices_client_defers_with_history() {
    let (client, peer) = crate::transport::stream_pair().unwrap();
    let (reader, writer) = client.into_split();
    let session = DaemonSession::new("session".into(), reader, writer, 1);
    let (_, mut peer_writer) = peer.into_split();

    let notification = ServerEvent::Notification {
        from_session: "bg".to_string(),
        from_name: None,
        notification_type: crate::protocol::NotificationType::Message {
            scope: Some("background_task".to_string()),
            channel: None,
            tldr: None,
        },
        message: "task finished".to_string(),
    };
    let mut json = serde_json::to_string(&turn_envelope(notification)).unwrap();
    json.push('\n');
    peer_writer.write_all(json.as_bytes()).await.unwrap();

    // Split the pumped event the way drain_idle_sessions does.
    let mut deferred_seen = false;
    for _ in 0..50 {
        if let Some(event) = session.try_read_event()
            && session.event_carries_history(&event)
        {
            session
                .deferred_history
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(event);
        }
        if session
            .deferred_history
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
            == 1
        {
            deferred_seen = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        deferred_seen,
        "clients without the notices capability receive notifications as text, so they defer"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn kv_cache_miss_no_notices_client_defers_with_history() {
    let (client, peer) = crate::transport::stream_pair().unwrap();
    let (reader, writer) = client.into_split();
    let session =
        DaemonSession::new("session".into(), reader, writer, 1).configure_mapper_for_tests(false);
    let (_, mut peer_writer) = peer.into_split();

    let miss = ServerEvent::KvCacheMiss {
        reason: "turn_boundary".to_string(),
        harness_caused: false,
        missed_tokens: 1200,
        expected_tokens: 400,
        read_tokens: 200,
        documented_cause: None,
        message: "KV cache miss".to_string(),
    };
    let mut json = serde_json::to_string(&turn_envelope(miss)).unwrap();
    json.push('\n');
    peer_writer.write_all(json.as_bytes()).await.unwrap();

    // Split the pumped event the way drain_idle_sessions does: without the
    // notices capability the mapper would render this as conversation text,
    // so it must queue behind the next prompt instead of escaping the turn.
    let mut deferred_seen = false;
    for _ in 0..50 {
        if let Some(event) = session.try_read_event()
            && session.event_carries_history(&event)
        {
            session
                .deferred_history
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(event);
        }
        if session
            .deferred_history
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
            == 1
        {
            deferred_seen = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        deferred_seen,
        "clients without the notices capability receive cache misses as text, so they defer"
    );
}

#[test]
fn initialize_advertises_compaction_and_notices_capabilities_parsed_together() {
    let capabilities = ClientCapabilities::from_params(&json!({
        "clientCapabilities": {
            "session": {"compaction": {}, "notices": {}},
            "subagents": {},
        }
    }));
    assert!(capabilities.compaction);
    assert!(capabilities.notices);
    assert!(capabilities.subagents);
    assert!(!ClientCapabilities::from_params(&json!({})).compaction);
}

#[test]
fn compaction_update_requires_client_capability() {
    let event = ServerEvent::Compaction {
        trigger: "background".into(),
        pre_tokens: None,
        post_tokens: None,
        tokens_saved: None,
        duration_ms: None,
        messages_dropped: None,
        messages_compacted: None,
        summary_chars: None,
        active_messages: None,
    };
    let mut mapper = EventMapper::new("session1".into(), AcpProfile::Standard, false, false);
    mapper.reconfigure(AcpProfile::Standard, false, false, false, false);
    assert!(
        mapper.map_event(event.clone()).is_empty(),
        "without the capability and the extended profile, compaction stays silent"
    );

    let mut mapper = EventMapper::new("session1".into(), AcpProfile::Full, false, false);
    mapper.reconfigure(AcpProfile::Full, false, false, false, false);
    let fallback = mapper.map_event(event.clone());
    assert_eq!(fallback.len(), 1);
    assert_eq!(fallback[0]["sessionUpdate"], "agent_message_chunk");

    let mut mapper = EventMapper::new("session1".into(), AcpProfile::Standard, false, false);
    mapper.reconfigure(AcpProfile::Standard, false, false, true, false);
    let updates = mapper.map_event(event);
    assert_eq!(updates.len(), 2);
    assert_eq!(updates[0]["sessionUpdate"], "compaction_update");
    assert_eq!(updates[0]["status"], "in_progress");
    assert_eq!(updates[1]["status"], "completed");
    let id = updates[0]["compactionId"].as_str().unwrap();
    assert_eq!(updates[1]["compactionId"].as_str().unwrap(), id);
    assert!(
        id.contains("session1"),
        "compaction ids stay opaque but unique"
    );
}

#[tokio::test]
async fn replay_history_includes_message_ids_and_tool_calls() {
    let message = crate::protocol::HistoryMessage {
        response_stats: None,
        role: "assistant".into(),
        content: "ran a tool".into(),
        tool_calls: Some(vec!["bash".into(), "read".into()]),
        tool_data: None,
    };
    let (buffer_tx, mut buffer_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let captured = tokio::io::BufWriter::new(CaptureWriter { tx: buffer_tx });
    let mut runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Jcode, None, None);
    runtime.stdout = Arc::new(Mutex::new(Box::new(captured) as _));

    runtime
        .replay_history("existing", vec![message])
        .await
        .expect("replay completes");

    let mut output = String::new();
    while let Ok(chunk) = buffer_rx.try_recv() {
        output.push_str(&String::from_utf8_lossy(&chunk));
    }
    let updates: Vec<Value> = output
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|value: &Value| value["method"] == "session/update")
        .map(|value: Value| value["params"]["update"].clone())
        .collect();
    assert_eq!(
        updates[0]["sessionUpdate"], "agent_message_chunk",
        "the text record replays first"
    );
    assert_eq!(updates[0]["messageId"], "jcode-history-0");
    assert_eq!(
        updates[1]["sessionUpdate"], "tool_call",
        "persisted tool calls replay as tool_call updates"
    );
    assert_eq!(
        updates[1]["toolCallId"], "jcode-history-0:0:bash",
        "replayed tool call ids embed message id, index, and name"
    );
    assert_eq!(updates[1]["status"], "completed");
    assert_eq!(updates[2]["toolCallId"], "jcode-history-0:1:read");
    assert_eq!(updates.len(), 3);
}
