//! Purpose: Exercise session list and fork, compaction, ask_user elicitation and between-turn events.
//! Invariants: Fixtures use private streams and a temporary JCODE_HOME; no daemon or provider runs.
//! Outbound module/file tree:
//! src/cli/acp/client_feature_tests.rs
//! ├── src/cli/acp.rs
//! ├── src/cli/acp/client_requests.rs
//! ├── src/cli/acp/daemon_events.rs
//! └── src/cli/acp/session_catalog.rs
use super::client_requests::{ask_user_answers, ask_user_elicitation};
use super::session_catalog::{list_sessions, split_session};
use super::*;
use crate::protocol::{AskUserOption, AskUserQuestion};
use std::time::Duration;

fn fixture() -> (
    AcpRuntime,
    Arc<DaemonSession>,
    crate::transport::Stream,
    BufReader<tokio::io::DuplexStream>,
) {
    let (client, daemon) = crate::transport::stream_pair().unwrap();
    let (reader, writer) = client.into_split();
    let mut session = DaemonSession::new("fixture".into(), reader, writer, 1);
    session.control_timeout = Duration::from_secs(5);
    let mut runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);
    let (output, capture) = tokio::io::duplex(65536);
    runtime.stdout = Arc::new(Mutex::new(Box::new(output)));
    (runtime, Arc::new(session), daemon, BufReader::new(capture))
}

async fn attach(runtime: &AcpRuntime, session: &Arc<DaemonSession>) {
    runtime
        .sessions
        .lock()
        .await
        .insert(session.session_id.clone(), Arc::clone(session));
}

async fn emit(writer: &mut WriteHalf, event: ServerEvent) {
    let line = format!("{}\n", serde_json::to_string(&event).unwrap());
    writer.write_all(line.as_bytes()).await.unwrap();
}

async fn next_json<R: tokio::io::AsyncBufRead + Unpin>(reader: &mut R) -> Value {
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
        .await
        .expect("no line within 5s")
        .unwrap();
    serde_json::from_str(&line).unwrap()
}

async fn next_request<R: tokio::io::AsyncBufRead + Unpin>(reader: &mut R) -> Request {
    serde_json::from_value(next_json(reader).await).unwrap()
}

fn questions() -> Vec<AskUserQuestion> {
    let option = |label: &str, description: &str| AskUserOption {
        label: label.into(),
        description: description.into(),
    };
    vec![
        AskUserQuestion {
            question: "Which color?".into(),
            header: "Color".into(),
            options: vec![option("Red", "warm"), option("Blue", "cool")],
            multi_select: false,
        },
        AskUserQuestion {
            question: "Which parts?".into(),
            header: "Parts".into(),
            options: vec![option("A", "first"), option("B", "second")],
            multi_select: true,
        },
    ]
}

#[test]
fn initialize_advertises_session_list_and_fork() {
    let result = initialize_result(&json!({}), AcpProfile::Standard);
    let caps = &result["agentCapabilities"]["sessionCapabilities"];
    assert_eq!(caps["list"], json!({}));
    assert_eq!(caps["fork"], json!({}));
}

#[test]
fn client_capabilities_enable_ask_user_and_compaction_updates() {
    let client = ClientRpc::default();
    client.observe_initialize(&json!({"clientCapabilities":{"fs":{}}}));
    assert!(!client.asks_user());
    assert!(!client.takes_compaction_updates());
    client.observe_initialize(&json!({"clientCapabilities":{
        "elicitation":{"form":{}},"session":{"compaction":{}}}}));
    assert!(client.asks_user());
    assert!(client.takes_compaction_updates());
}

#[test]
fn ask_user_questions_map_to_a_form_and_answers_map_back() {
    let questions = questions();
    let params = ask_user_elicitation("s1", &questions);
    assert_eq!(params["mode"], "form");
    assert_eq!(params["sessionId"], "s1");
    assert!(params.get("toolCallId").is_none());
    let properties = &params["requestedSchema"]["properties"];
    assert_eq!(properties["q1"]["type"], "string");
    assert_eq!(properties["q1"]["title"], "Color");
    assert_eq!(properties["q1"]["description"], "Which color?");
    assert_eq!(
        properties["q1"]["oneOf"][0],
        json!({"const":"Red","title":"Red","description":"warm"})
    );
    assert_eq!(properties["q2"]["type"], "array");
    assert_eq!(properties["q2"]["items"]["anyOf"][1]["const"], "B");

    let accepted = json!({"action":"accept","content":{"q1":"Teal","q2":["A","B"]}});
    let answers = ask_user_answers(&questions, &accepted).unwrap();
    assert_eq!(answers[0].question, "Which color?");
    assert_eq!(answers[0].answers, ["Teal"]);
    assert_eq!(answers[1].answers, ["A", "B"]);
    let partial = ask_user_answers(&questions, &json!({"action":"accept","content":{}})).unwrap();
    assert!(partial[1].answers.is_empty());
    for action in ["decline", "cancel"] {
        assert!(ask_user_answers(&questions, &json!({ "action": action })).is_none());
    }
}

#[tokio::test]
async fn ask_user_round_trips_through_a_client_elicitation() {
    let (runtime, session, daemon, mut output) = fixture();
    runtime
        .client
        .observe_initialize(&json!({"clientCapabilities":{"elicitation":{"form":{}}}}));
    attach(&runtime, &session).await;
    runtime.spawn_idle_events(Arc::clone(&session));
    let (read, mut write) = daemon.into_split();
    emit(
        &mut write,
        ServerEvent::AskUser {
            request_id: "ask-1".into(),
            tool_call_id: "call-1".into(),
            questions: questions(),
        },
    )
    .await;
    let request = next_json(&mut output).await;
    assert_eq!(request["method"], "elicitation/create");
    let reply = json!({"jsonrpc":"2.0","id":request["id"],"result":{"action":"accept","content":{"q1":"Red"}}});
    assert!(runtime.route_client_response(&reply.to_string()));
    let Request::AskUserResponse {
        request_id,
        answers,
        ..
    } = next_request(&mut BufReader::new(read)).await
    else {
        panic!("expected the ask_user answer");
    };
    assert_eq!(request_id, "ask-1");
    assert_eq!(answers.unwrap()[0].answers, ["Red"]);
}

#[tokio::test]
async fn client_requests_resolve_errors_and_ignore_other_messages() {
    let (runtime, session, _daemon, mut output) = fixture();
    let caller = runtime.clone();
    let pending = tokio::spawn(async move {
        caller
            .request_client(&session, "elicitation/create", json!({}))
            .await
    });
    let request = next_json(&mut output).await;
    assert_eq!(request["id"], 1, "ids start at 1");
    assert!(!runtime.route_client_response(r#"{"jsonrpc":"2.0","method":"session/cancel"}"#));
    assert!(!runtime.route_client_response("not json"));
    let reply = json!({"jsonrpc":"2.0","id":request["id"],"error":{"code":-32601,"message":"no"}});
    assert!(runtime.route_client_response(&reply.to_string()));
    assert_eq!(
        pending.await.unwrap().unwrap(),
        None,
        "an error is unanswered"
    );
    // A late answer to a request that already ended is consumed, never answered back.
    assert!(runtime.route_client_response(&reply.to_string()));
}

#[tokio::test]
async fn events_between_turns_reach_the_client_and_requests_take_the_reader_back() {
    let (runtime, session, daemon, mut output) = fixture();
    attach(&runtime, &session).await;
    runtime.spawn_idle_events(Arc::clone(&session));
    let (read, mut write) = daemon.into_split();
    let mut read = BufReader::new(read);
    let text = |text: &str| ServerEvent::TextDelta { text: text.into() };
    emit(&mut write, text("background task finished")).await;
    let update = next_json(&mut output).await;
    assert_eq!(update["method"], "session/update");
    assert_eq!(
        update["params"]["update"]["sessionUpdate"],
        "agent_message_chunk"
    );
    assert_eq!(
        update["params"]["update"]["content"]["text"],
        "background task finished"
    );

    // A reserved session reads its own reply; the idle reader must not take it.
    session.prompt_running.store(true, Ordering::SeqCst);
    let id = session.next_id();
    session.send(&Request::Ping { id }).await.unwrap();
    assert!(matches!(
        next_request(&mut read).await,
        Request::Ping { .. }
    ));
    emit(&mut write, ServerEvent::Done { id }).await;
    let reply = tokio::time::timeout(Duration::from_secs(5), session.read_event())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(reply, ServerEvent::Done { id: done } if done == id));

    // Ending the reservation hands reading back to the idle reader.
    drop(control::PromptGuard(Arc::clone(&session)));
    emit(&mut write, text("later")).await;
    let update = next_json(&mut output).await;
    assert_eq!(update["params"]["update"]["content"]["text"], "later");
}

#[tokio::test]
async fn compact_starts_compaction_and_reports_completion_under_one_id() {
    let (runtime, session, daemon, mut output) = fixture();
    runtime
        .client
        .observe_initialize(&json!({"clientCapabilities":{"session":{"compaction":{}}}}));
    attach(&runtime, &session).await;
    session.prompt_running.store(true, Ordering::SeqCst);
    let owner = runtime.clone();
    let prompt = Arc::clone(&session);
    let task = tokio::spawn(async move {
        owner
            .run_prompt(
                json!(7),
                prompt,
                "/compact keep the auth notes".into(),
                vec![],
                None,
            )
            .await
    });
    let (read, mut write) = daemon.into_split();
    let Request::Compact { id, focus } = next_request(&mut BufReader::new(read)).await else {
        panic!("expected a compact request");
    };
    assert_eq!(focus.as_deref(), Some("keep the auth notes"));
    emit(
        &mut write,
        ServerEvent::CompactResult {
            id,
            message: "Compacting context".into(),
            success: true,
        },
    )
    .await;
    let started = next_json(&mut output).await;
    let update = &started["params"]["update"];
    assert_eq!(update["sessionUpdate"], "compaction_update");
    assert_eq!(update["status"], "in_progress");
    let compaction_id = update["compactionId"].clone();
    let message = next_json(&mut output).await;
    assert_eq!(
        message["params"]["update"]["content"]["text"],
        "Compacting context"
    );
    assert_eq!(
        next_json(&mut output).await["result"]["stopReason"],
        "end_turn"
    );
    task.await.unwrap().unwrap();

    runtime.spawn_idle_events(Arc::clone(&session));
    emit(
        &mut write,
        ServerEvent::Compaction {
            trigger: "manual".into(),
            pre_tokens: None,
            post_tokens: None,
            tokens_saved: None,
            duration_ms: None,
            messages_dropped: None,
            messages_compacted: None,
            summary_chars: None,
            active_messages: None,
        },
    )
    .await;
    let done = next_json(&mut output).await;
    assert_eq!(done["params"]["update"]["status"], "completed");
    assert_eq!(done["params"]["update"]["compactionId"], compaction_id);
}

#[tokio::test]
async fn compact_reaches_claude_code_as_a_prompt() {
    let (client, daemon) = crate::transport::stream_pair().unwrap();
    let (reader, writer) = client.into_split();
    let session = Arc::new(
        DaemonSession::new("cc".into(), reader, writer, 1).with_ui_state(SessionUiState {
            provider_name: Some("Claude Code".into()),
            ..Default::default()
        }),
    );
    let mut runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);
    let (stdout, _capture) = tokio::io::duplex(65536);
    runtime.stdout = Arc::new(Mutex::new(Box::new(stdout)));
    session.prompt_running.store(true, Ordering::SeqCst);
    let prompt = Arc::clone(&session);
    let task = tokio::spawn(async move {
        runtime
            .run_prompt(json!(1), prompt, "/compact".into(), vec![], None)
            .await
    });
    let (read, mut write) = daemon.into_split();
    let Request::Message { id, content, .. } = next_request(&mut BufReader::new(read)).await else {
        panic!("Claude Code should receive /compact as a message");
    };
    assert_eq!(content, "/compact");
    emit(&mut write, ServerEvent::Done { id }).await;
    task.await.unwrap().unwrap();
}

#[test]
fn compact_takes_optional_instructions_with_the_tui_grammar() {
    assert_eq!(
        parse_acp_slash_command("/compact").unwrap().unwrap(),
        AcpSlashCommand::Compact(None)
    );
    assert_eq!(
        parse_acp_slash_command("/compact keep the failing test")
            .unwrap()
            .unwrap(),
        AcpSlashCommand::Compact(Some("keep the failing test".into()))
    );
    assert!(
        parse_acp_slash_command("/compact mode semantic")
            .unwrap()
            .is_err()
    );
}

#[tokio::test]
async fn fork_splits_the_source_through_the_daemon() {
    let (_runtime, session, daemon, _output) = fixture();
    let source = Arc::clone(&session);
    let split = tokio::spawn(async move { split_session(&source).await });
    let (read, mut write) = daemon.into_split();
    let Request::Split { id, feedback_role } = next_request(&mut BufReader::new(read)).await else {
        panic!("expected a split request");
    };
    assert_eq!(feedback_role, None);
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
    assert!(!session.prompt_running.load(Ordering::SeqCst));

    session.prompt_running.store(true, Ordering::SeqCst);
    let busy = split_session(&session).await.unwrap_err();
    assert!(busy.to_string().contains("busy"));
}

#[test]
fn session_list_pages_the_index_for_one_cwd() {
    let _env = crate::storage::lock_test_env();
    struct RestoreHome(Option<std::ffi::OsString>);
    impl Drop for RestoreHome {
        fn drop(&mut self) {
            match &self.0 {
                Some(home) => crate::env::set_var("JCODE_HOME", home),
                None => crate::env::remove_var("JCODE_HOME"),
            }
        }
    }
    let _restore = RestoreHome(std::env::var_os("JCODE_HOME"));
    let home = tempfile::tempdir().unwrap();
    crate::env::set_var("JCODE_HOME", home.path());
    let entry =
        |id: String, dir: &str, at: i64| crate::recent_session_index::RecentSessionMetadata {
            session_id: id,
            working_dir: Some(dir.into()),
            generated_title: Some("generated".into()),
            custom_title: None,
            todo_title: None,
            saved: false,
            save_label: None,
            updated_at_ms: at,
            last_active_at_ms: None,
        };
    for index in 0..105 {
        crate::recent_session_index::upsert(&entry(format!("s{index:03}"), "/proj", 1_000 + index))
            .unwrap();
    }
    crate::recent_session_index::upsert(&entry("elsewhere".into(), "/other", 9_999)).unwrap();
    // The daemon saves an untitled placeholder on each attach; it is not listed.
    let mut placeholder = entry("placeholder".into(), "/proj", 99_999);
    placeholder.generated_title = None;
    crate::recent_session_index::upsert(&placeholder).unwrap();

    let first = list_sessions(&json!({"cwd":"/proj/"})).unwrap();
    let sessions = first["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 100);
    assert_eq!(sessions[0]["sessionId"], "s104");
    assert_eq!(sessions[0]["cwd"], "/proj");
    assert_eq!(sessions[0]["title"], "generated");
    assert!(
        sessions[0]["updatedAt"]
            .as_str()
            .unwrap()
            .starts_with("1970-01-01T00:00:01")
    );
    assert_eq!(first["nextCursor"], "100");

    let rest = list_sessions(&json!({"cwd":"/proj","cursor":"100"})).unwrap();
    assert_eq!(rest["sessions"].as_array().unwrap().len(), 5);
    assert!(rest.get("nextCursor").is_none());

    let all = list_sessions(&json!({})).unwrap();
    assert_eq!(all["sessions"][0]["sessionId"], "elsewhere");
    assert!(list_sessions(&json!({"cursor":"x"})).is_err());
}

#[path = "client_request_tests.rs"]
mod client_request_tests;
