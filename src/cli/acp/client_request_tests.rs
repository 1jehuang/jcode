//! Purpose: Exercise agent-to-client requests (ask_user forms and permission prompts) and a fork beside the idle reader.
//! Invariants: Fixtures use private streams; no daemon, provider or client process runs.
//! Outbound module/file tree:
//! src/cli/acp/client_request_tests.rs
//! └── src/cli/acp/client_feature_tests.rs
//! Inbound consuming file tree:
//! src/cli/acp/client_request_tests.rs
//! └── src/cli/acp/client_feature_tests.rs
use super::*;

fn approval(n: u32) -> ServerEvent {
    ServerEvent::ToolApproval {
        request_id: format!("r{n}"),
        tool_call_id: format!("toolu_{n}"),
        tool_name: "write".into(),
        input: json!({"file_path": "/work/notes.md", "content": "x"}),
    }
}

fn ask_user() -> ServerEvent {
    ServerEvent::AskUser {
        request_id: "ask-1".into(),
        tool_call_id: "toolu_ask".into(),
        questions: questions(),
    }
}

/// Starts an idle-read session that asks one question and one permission, and
/// returns the two client requests (elicitation first).
async fn open_two_requests() -> (
    AcpRuntime,
    Arc<DaemonSession>,
    BufReader<ReadHalf>,
    WriteHalf,
    BufReader<tokio::io::DuplexStream>,
    Value,
    Value,
) {
    let (runtime, session, daemon, mut output) = fixture();
    runtime
        .client
        .observe_initialize(&json!({"clientCapabilities":{"elicitation":{"form":{}}}}));
    attach(&runtime, &session).await;
    runtime.spawn_idle_events(Arc::clone(&session));
    let (read, mut write) = daemon.into_split();
    emit(&mut write, ask_user()).await;
    let elicitation = next_json(&mut output).await;
    emit(&mut write, approval(1)).await;
    let permission = next_json(&mut output).await;
    (
        runtime,
        session,
        BufReader::new(read),
        write,
        output,
        elicitation,
        permission,
    )
}

/// The daemon answers in either order; returns (ask_user answers, approval allow).
async fn two_answers(
    read: &mut BufReader<ReadHalf>,
) -> (Option<Vec<crate::protocol::AskUserAnswer>>, bool) {
    let (mut answers, mut allow) = (None, None);
    for _ in 0..2 {
        match next_request(read).await {
            Request::AskUserResponse {
                request_id,
                answers: got,
                ..
            } => {
                assert_eq!(request_id, "ask-1");
                answers = Some(got);
            }
            Request::ToolApprovalResponse {
                request_id,
                allow: got,
                ..
            } => {
                assert_eq!(request_id, "r1");
                allow = Some(got);
            }
            other => panic!("unexpected daemon request {other:?}"),
        }
    }
    (answers.unwrap(), allow.unwrap())
}

#[tokio::test]
async fn ask_user_and_permissions_share_one_request_sequence() {
    let (runtime, _session, mut read, _write, _output, elicitation, permission) =
        open_two_requests().await;
    assert_eq!(elicitation["method"], "elicitation/create");
    assert_eq!(permission["method"], "session/request_permission");
    // One counter from 1, so the ids never collide.
    assert_eq!(
        (&elicitation["id"], &permission["id"]),
        (&json!(1), &json!(2))
    );
    assert_eq!(permission["params"]["toolCall"]["toolCallId"], "toolu_1");
    let allow = json!({"jsonrpc":"2.0","id":2,"result":{"outcome":{"outcome":"selected","optionId":"allow_once"}}});
    let accept =
        json!({"jsonrpc":"2.0","id":1,"result":{"action":"accept","content":{"q1":"Blue"}}});
    assert!(runtime.route_client_response(&allow.to_string()));
    assert!(runtime.route_client_response(&accept.to_string()));
    let (answers, allow) = two_answers(&mut read).await;
    assert_eq!(answers.unwrap()[0].answers, ["Blue"]);
    assert!(allow);
}

#[tokio::test]
async fn session_cancel_dismisses_and_rejects_open_requests() {
    let (runtime, _session, mut read, _write, _output, elicitation, _permission) =
        open_two_requests().await;
    runtime
        .handle_session_cancel(JsonRpcMessage {
            id: None,
            method: Some("session/cancel".into()),
            params: json!({"sessionId": "fixture"}),
        })
        .await
        .unwrap();
    // Between turns there is no daemon interrupt, so both get an explicit answer.
    assert_eq!(two_answers(&mut read).await, (None, false));
    // The client's late answer finds nothing waiting and is dropped.
    let late = json!({"jsonrpc":"2.0","id":elicitation["id"],"result":{"action":"accept","content":{"q1":"Red"}}});
    assert!(runtime.route_client_response(&late.to_string()));
}

#[tokio::test]
async fn disconnect_dismisses_and_rejects_open_and_later_requests() {
    let (runtime, _session, mut read, mut write, mut output, _elicitation, _permission) =
        open_two_requests().await;
    runtime.client.disconnect();
    assert_eq!(two_answers(&mut read).await, (None, false));
    // A request after the disconnect is rejected without asking anyone.
    emit(&mut write, approval(2)).await;
    let Request::ToolApprovalResponse {
        request_id, allow, ..
    } = next_request(&mut read).await
    else {
        panic!("expected a rejection");
    };
    assert_eq!((request_id.as_str(), allow), ("r2", false));
    let nothing = tokio::time::timeout(Duration::from_millis(200), next_json(&mut output)).await;
    assert!(nothing.is_err(), "nothing is written to a gone client");
}

#[tokio::test]
async fn fork_gets_the_split_reply_while_the_source_idle_reader_runs() {
    let (runtime, session, daemon, mut output) = fixture();
    attach(&runtime, &session).await;
    runtime.spawn_idle_events(Arc::clone(&session));
    let (read, mut write) = daemon.into_split();
    let mut read = BufReader::new(read);
    emit(
        &mut write,
        ServerEvent::TextDelta {
            text: "idle".into(),
        },
    )
    .await;
    assert_eq!(
        next_json(&mut output).await["params"]["update"]["content"]["text"],
        "idle"
    );
    let source = Arc::clone(&session);
    let split = tokio::spawn(async move { split_session(&source).await });
    let Request::Split { id, .. } = next_request(&mut read).await else {
        panic!("expected a split request");
    };
    emit(
        &mut write,
        ServerEvent::SplitResponse {
            id,
            new_session_id: "session_child".into(),
            new_session_name: "child".into(),
        },
    )
    .await;
    assert_eq!(split.await.unwrap().unwrap(), "session_child");
}
