//! Purpose: Verify ACP session modes, `session/set_mode` and the `session/request_permission` round trip.
//! Invariants: Protocol fixtures use private streams and never contact a daemon or provider.
use super::*;
use std::time::Duration;
use tokio::io::DuplexStream;

fn fixture() -> (
    AcpRuntime,
    Arc<DaemonSession>,
    BufReader<ReadHalf>,
    WriteHalf,
    BufReader<DuplexStream>,
) {
    let (client, daemon) = crate::transport::stream_pair().unwrap();
    let (reader, writer) = client.into_split();
    let session = Arc::new(DaemonSession::new("fixture".into(), reader, writer, 1));
    let mut runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);
    let (output, capture) = tokio::io::duplex(1 << 20);
    runtime.stdout = Arc::new(Mutex::new(Box::new(output)));
    let (daemon_read, daemon_write) = daemon.into_split();
    (
        runtime,
        session,
        BufReader::new(daemon_read),
        daemon_write,
        BufReader::new(capture),
    )
}

async fn emit(writer: &mut WriteHalf, event: ServerEvent) {
    let line = format!("{}\n", serde_json::to_string(&event).unwrap());
    writer.write_all(line.as_bytes()).await.unwrap();
}

/// Next request the ACP adapter sent to the daemon.
async fn daemon_request(reader: &mut BufReader<ReadHalf>) -> Request {
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
        .await
        .expect("no daemon request")
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

/// Next ACP output frame matching `pick`.
async fn acp_output(output: &mut BufReader<DuplexStream>, pick: impl Fn(&Value) -> bool) -> Value {
    loop {
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(5), output.read_line(&mut line))
            .await
            .expect("no ACP output")
            .unwrap();
        let value: Value = serde_json::from_str(&line).unwrap();
        if pick(&value) {
            return value;
        }
    }
}

fn prompt(
    runtime: &AcpRuntime,
    session: &Arc<DaemonSession>,
    text: &str,
) -> tokio::task::JoinHandle<Result<()>> {
    session.prompt_running.store(true, Ordering::SeqCst);
    let (runtime, session, text) = (runtime.clone(), session.clone(), text.to_string());
    tokio::spawn(async move {
        runtime
            .run_prompt(json!(1), session, text, vec![], None)
            .await
    })
}

fn write_approval(n: u32) -> ServerEvent {
    ServerEvent::ToolApproval {
        request_id: format!("r{n}"),
        tool_call_id: format!("call-{n}"),
        tool_name: "write".into(),
        input: json!({"file_path": "/work/notes.md", "content": "x"}),
    }
}

#[test]
fn sessions_advertise_default_and_plan_modes() {
    for planning in [false, true] {
        let state = SessionUiState {
            planning_mode: planning,
            ..Default::default()
        };
        let mut result = json!({"sessionId": "s"});
        insert_session_configuration(&mut result, &state);
        let modes = &result["modes"];
        assert_eq!(
            modes["currentModeId"],
            if planning { "plan" } else { "default" }
        );
        let ids: Vec<&str> = modes["availableModes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|mode| mode["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["default", "plan"]);
    }
}

#[tokio::test]
async fn set_mode_toggles_daemon_planning_and_reports_the_mode() {
    let (runtime, session, mut daemon, mut write, mut output) = fixture();
    runtime
        .sessions
        .lock()
        .await
        .insert("fixture".into(), session.clone());
    for (mode, planning) in [("plan", true), ("default", false)] {
        let task = tokio::spawn({
            let runtime = runtime.clone();
            async move {
                runtime
                    .handle_set_mode(JsonRpcMessage {
                        id: Some(json!(7)),
                        method: Some("session/set_mode".into()),
                        params: json!({"sessionId": "fixture", "modeId": mode}),
                    })
                    .await
            }
        });
        let Request::SetPlanningMode { id, enabled } = daemon_request(&mut daemon).await else {
            panic!("expected set_planning_mode");
        };
        assert_eq!(enabled, planning);
        emit(&mut write, ServerEvent::Done { id }).await;
        task.await.unwrap().unwrap();
        assert_eq!(
            acp_output(&mut output, |v| v["id"] == 7).await["result"],
            json!({})
        );
        let update = acp_output(&mut output, |v| v["method"] == "session/update").await;
        assert_eq!(
            update["params"]["update"],
            json!({"sessionUpdate": "current_mode_update", "currentModeId": mode})
        );
        assert_eq!(session.ui_state.lock().await.planning_mode, planning);
    }
    runtime
        .handle_set_mode(JsonRpcMessage {
            id: Some(json!(8)),
            method: Some("session/set_mode".into()),
            params: json!({"sessionId": "fixture", "modeId": "bypass"}),
        })
        .await
        .unwrap();
    let error = acp_output(&mut output, |v| v["id"] == 8).await;
    assert_eq!(error["error"]["code"], JSONRPC_INVALID_PARAMS);
}

#[tokio::test]
async fn permission_round_trip_honours_reject_and_allow_always() {
    let (runtime, session, mut daemon, mut write, mut output) = fixture();
    let task = prompt(&runtime, &session, "edit the notes");
    let Request::Message {
        id: prompt_id,
        system_reminder,
        ..
    } = daemon_request(&mut daemon).await
    else {
        panic!("expected the prompt");
    };
    assert!(system_reminder.is_none(), "default mode adds no reminder");
    for (n, option, allow) in [(1, "reject_once", false), (2, "allow_always", true)] {
        emit(&mut write, write_approval(n)).await;
        let request =
            acp_output(&mut output, |v| v["method"] == "session/request_permission").await;
        assert!(request["id"].as_u64().unwrap() > 0);
        let call = &request["params"]["toolCall"];
        assert_eq!(request["params"]["sessionId"], "fixture");
        assert_eq!(call["toolCallId"], format!("call-{n}"));
        assert_eq!(call["kind"], "edit");
        assert_eq!(call["locations"], json!([{"path": "/work/notes.md"}]));
        let kinds: Vec<&str> = request["params"]["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|option| option["kind"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["allow_once", "allow_always", "reject_once"]);
        let response = json!({"jsonrpc": "2.0", "id": request["id"],
            "result": {"outcome": {"outcome": "selected", "optionId": option}}});
        assert!(runtime.route_client_response(&response.to_string()));
        let Request::ToolApprovalResponse {
            request_id,
            allow: answered,
            ..
        } = daemon_request(&mut daemon).await
        else {
            panic!("expected the approval answer");
        };
        assert_eq!((request_id, answered), (format!("r{n}"), allow));
    }
    // Allowed for the session: the next write is approved without asking.
    emit(&mut write, write_approval(3)).await;
    let Request::ToolApprovalResponse {
        request_id, allow, ..
    } = daemon_request(&mut daemon).await
    else {
        panic!("expected the approval answer");
    };
    assert_eq!((request_id.as_str(), allow), ("r3", true));
    emit(&mut write, ServerEvent::Done { id: prompt_id }).await;
    task.await.unwrap().unwrap();
    let result = acp_output(&mut output, |v| v["id"] == 1).await;
    assert_eq!(result["result"]["stopReason"], "end_turn");
    // A response to nothing we asked is consumed, not answered as a request.
    assert!(runtime.route_client_response(r#"{"jsonrpc":"2.0","id":99,"result":{}}"#));
}

#[tokio::test]
async fn cancel_while_permission_is_pending_ends_the_prompt_cancelled() {
    let (runtime, session, mut daemon, mut write, mut output) = fixture();
    runtime
        .sessions
        .lock()
        .await
        .insert("fixture".into(), session.clone());
    let task = prompt(&runtime, &session, "edit the notes");
    let Request::Message { id: prompt_id, .. } = daemon_request(&mut daemon).await else {
        panic!("expected the prompt");
    };
    emit(&mut write, write_approval(1)).await;
    acp_output(&mut output, |v| v["method"] == "session/request_permission").await;
    runtime
        .handle_session_cancel(JsonRpcMessage {
            id: None,
            method: Some("session/cancel".into()),
            params: json!({"sessionId": "fixture"}),
        })
        .await
        .unwrap();
    assert!(matches!(
        daemon_request(&mut daemon).await,
        Request::Cancel { .. }
    ));
    emit(&mut write, ServerEvent::Done { id: prompt_id }).await;
    task.await.unwrap().unwrap();
    let result = acp_output(&mut output, |v| v["id"] == 1).await;
    assert_eq!(result["result"]["stopReason"], "cancelled");
}

#[tokio::test]
async fn plan_mode_asks_for_a_plan_and_reports_it_as_a_plan_update() {
    let (runtime, session, mut daemon, mut write, mut output) = fixture();
    session.ui_state.lock().await.planning_mode = true;
    let task = prompt(&runtime, &session, "add caching");
    let Request::Message {
        id: prompt_id,
        system_reminder,
        ..
    } = daemon_request(&mut daemon).await
    else {
        panic!("expected the prompt");
    };
    assert_eq!(system_reminder.as_deref(), Some(PLAN_MODE_REMINDER));
    for event in [
        ServerEvent::TextDelta {
            text: "Let me look first.".into(),
        },
        ServerEvent::ToolStart {
            id: "t1".into(),
            name: "read".into(),
        },
        ServerEvent::TextDelta {
            text: "1. Cache the catalog.\n".into(),
        },
        ServerEvent::Done { id: prompt_id },
    ] {
        emit(&mut write, event).await;
    }
    task.await.unwrap().unwrap();
    let update = acp_output(&mut output, |v| {
        v["params"]["update"]["sessionUpdate"] == "plan_update"
    })
    .await;
    let plan = &update["params"]["update"]["plan"];
    assert_eq!(plan["type"], "markdown");
    assert_eq!(plan["content"], "1. Cache the catalog.");
    let result = acp_output(&mut output, |v| v["id"] == 1).await;
    assert_eq!(result["result"]["stopReason"], "end_turn");
}

#[tokio::test]
async fn set_mode_gets_its_reply_while_the_idle_reader_runs() {
    let (runtime, session, mut daemon, mut write, mut output) = fixture();
    runtime
        .sessions
        .lock()
        .await
        .insert("fixture".into(), session.clone());
    runtime.spawn_idle_events(session.clone());
    let text = |text: &str| ServerEvent::TextDelta { text: text.into() };
    emit(&mut write, text("idle")).await;
    let idle = acp_output(&mut output, |v| v["method"] == "session/update").await;
    assert_eq!(idle["params"]["update"]["content"]["text"], "idle");

    let task = {
        let runtime = runtime.clone();
        tokio::spawn(async move {
            runtime
                .handle_set_mode(JsonRpcMessage {
                    id: Some(json!(7)),
                    method: Some("session/set_mode".into()),
                    params: json!({"sessionId": "fixture", "modeId": "plan"}),
                })
                .await
        })
    };
    let Request::SetPlanningMode { id, enabled } = daemon_request(&mut daemon).await else {
        panic!("expected set_planning_mode");
    };
    assert!(enabled);
    // An unrelated event before the reply waits for the idle reader; the reply is ours.
    emit(&mut write, text("meanwhile")).await;
    emit(&mut write, ServerEvent::Done { id }).await;
    task.await.unwrap().unwrap();
    assert_eq!(
        acp_output(&mut output, |v| v["id"] == 7).await["result"],
        json!({})
    );
    let mode = acp_output(&mut output, |v| v["method"] == "session/update").await;
    assert_eq!(mode["params"]["update"]["currentModeId"], "plan");
    let later = acp_output(&mut output, |v| v["method"] == "session/update").await;
    assert_eq!(later["params"]["update"]["content"]["text"], "meanwhile");
}

#[tokio::test]
async fn plan_mode_todos_and_proposed_plan_are_separate_plans() {
    let (runtime, session, mut daemon, mut write, mut output) = fixture();
    session.ui_state.lock().await.planning_mode = true;
    let task = prompt(&runtime, &session, "add caching");
    let Request::Message { id: prompt_id, .. } = daemon_request(&mut daemon).await else {
        panic!("expected the prompt");
    };
    let todos = json!({"todos":[{"content":"Read the catalog","status":"in_progress"}]});
    emit(
        &mut write,
        ServerEvent::Todos {
            session_id: "fixture".into(),
            payload: todos.to_string(),
            pushes: true,
        },
    )
    .await;
    emit(
        &mut write,
        ServerEvent::TextDelta {
            text: "1. Cache the catalog.".into(),
        },
    )
    .await;
    emit(&mut write, ServerEvent::Done { id: prompt_id }).await;
    task.await.unwrap().unwrap();
    // T3 keeps `plan` as the turn's todo list and each plan_update planId as a
    // proposed plan, so the two never overwrite each other.
    let todo = acp_output(&mut output, |v| {
        v["params"]["update"]["sessionUpdate"] == "plan"
    })
    .await;
    assert_eq!(
        todo["params"]["update"]["entries"][0]["content"],
        "Read the catalog"
    );
    let proposed = acp_output(&mut output, |v| {
        v["params"]["update"]["sessionUpdate"] == "plan_update"
    })
    .await;
    let plan = &proposed["params"]["update"]["plan"];
    assert_eq!(plan["planId"], format!("jcode-plan-{prompt_id}"));
    assert_eq!(plan["content"], "1. Cache the catalog.");
}

#[path = "prompt_queue_tests.rs"]
mod prompt_queue;
