//! Purpose: Exercise the `_jcode/*` ACP extension against a scripted daemon.
//! Invariants: Fixtures use private streams; no live daemon, provider or socket is touched.
//! Outbound module/file tree:
//! src/cli/acp/jcode_ext_tests.rs
//! ├── src/cli/acp.rs
//! ├── src/cli/acp/jcode_ext.rs
//! └── external: tokio [test]
use super::jcode_ext::{SessionExt, account_usage, opted_in};
use super::*;
use crate::protocol::{AccountUsageSnapshot, NotificationType};
use tokio::io::DuplexStream;

const WAIT: std::time::Duration = std::time::Duration::from_secs(2);

struct Fixture {
    runtime: AcpRuntime,
    session: Arc<DaemonSession>,
    requests: BufReader<ReadHalf>,
    events: WriteHalf,
    output: BufReader<DuplexStream>,
}

impl Fixture {
    async fn new(extensions: &[&str]) -> Self {
        let (client, peer) = crate::transport::stream_pair().unwrap();
        let (reader, writer) = client.into_split();
        let session = Arc::new(DaemonSession::new("parent".into(), reader, writer, 1));
        let mut runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);
        let (output, capture) = tokio::io::duplex(1 << 20);
        runtime.stdout = Arc::new(Mutex::new(Box::new(output)));
        runtime
            .jcode_ext
            .set(extensions.iter().map(|s| s.to_string()).collect())
            .unwrap();
        runtime
            .sessions
            .lock()
            .await
            .insert("parent".into(), session.clone());
        let (requests, events) = peer.into_split();
        Self {
            runtime,
            session,
            requests: BufReader::new(requests),
            events,
            output: BufReader::new(capture),
        }
    }

    async fn rpc(&self, line: Value) {
        self.runtime
            .handle_message(JsonRpcMessage::parse(&line.to_string()).unwrap())
            .await
            .unwrap();
    }

    async fn prompt(&self) {
        self.runtime
            .handle_session_prompt(
                JsonRpcMessage::parse(
                    &json!({"jsonrpc":"2.0","id":10,"method":"session/prompt",
                    "params":{"sessionId":"parent","prompt":[{"type":"text","text":"hello"}]}})
                    .to_string(),
                )
                .unwrap(),
            )
            .await
            .unwrap();
    }

    async fn steer(&self, rpc_id: u64) {
        self.rpc(json!({"jsonrpc":"2.0","id":rpc_id,"method":"_jcode/steer",
            "params":{"sessionId":"parent","clientId":"s1","prompt":[{"type":"text","text":"also X"}]}}))
        .await;
    }

    /// Next request the ACP layer wrote to the daemon.
    async fn request(&mut self) -> Request {
        let mut line = String::new();
        tokio::time::timeout(WAIT, self.requests.read_line(&mut line))
            .await
            .expect("expected a daemon request")
            .unwrap();
        serde_json::from_str(&line).unwrap()
    }

    async fn event(&mut self, event: Value) {
        self.events
            .write_all(format!("{event}\n").as_bytes())
            .await
            .unwrap();
    }

    /// Next JSON-RPC frame the ACP layer wrote to its client.
    async fn out(&mut self) -> Value {
        let mut line = String::new();
        tokio::time::timeout(WAIT, self.output.read_line(&mut line))
            .await
            .expect("expected ACP output")
            .unwrap();
        serde_json::from_str(&line).unwrap()
    }

    /// Start a prompt and a steer; returns the soft interrupt's request id.
    async fn prompt_and_steer(&mut self) -> u64 {
        self.prompt().await;
        assert!(matches!(
            self.request().await,
            Request::Message { id: 1, .. }
        ));
        self.steer(11).await;
        let Request::SoftInterrupt {
            id,
            content,
            client_id,
            ..
        } = self.request().await
        else {
            panic!("expected soft interrupt");
        };
        assert_eq!(
            (content.as_str(), client_id.as_deref()),
            ("also X", Some("s1"))
        );
        let reply = self.out().await;
        assert_eq!(reply["id"], 11);
        assert_eq!(reply["result"], json!({"queued": true, "clientId": "s1"}));
        id
    }
}

fn steer_update(frame: &Value) -> (&str, Option<&str>) {
    assert_eq!(frame["method"], "_jcode/steer_update", "{frame}");
    assert_eq!(frame["params"]["clientId"], "s1");
    assert_eq!(frame["params"]["content"], "also X");
    (
        frame["params"]["status"].as_str().unwrap(),
        frame["params"]["point"].as_str(),
    )
}

#[test]
fn announcement_and_opt_in_list_known_extensions_only() {
    let full = initialize_result(&json!({}), AcpProfile::Full);
    let jcode = &full["agentCapabilities"]["_meta"]["jcode"];
    assert_eq!(jcode["profile"], "full");
    assert_eq!(jcode["extensionVersion"], 1);
    assert_eq!(
        jcode["extensions"],
        json!([
            "raw_server_event",
            "steer",
            "subagents",
            "background_tasks",
            "usage"
        ])
    );
    let params =
        json!({"clientCapabilities":{"_meta":{"jcode":{"extensions":["steer","bogus","usage"]}}}});
    assert_eq!(opted_in(&params), vec!["steer", "usage"]);
    assert!(opted_in(&json!({"clientCapabilities":{}})).is_empty());
}

#[tokio::test]
async fn initialize_records_the_client_opt_in() {
    let mut fx = Fixture::new(&[]).await;
    // A fresh runtime: the fixture's opt-in was already set, so use another one.
    let mut runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);
    let (output, _capture) = tokio::io::duplex(1 << 16);
    runtime.stdout = Arc::new(Mutex::new(Box::new(output)));
    runtime
        .handle_message(
            JsonRpcMessage::parse(&json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{
                "protocolVersion":1,"clientCapabilities":{"_meta":{"jcode":{"extensions":["subagents"]}}}}})
            .to_string())
            .unwrap(),
        )
        .await
        .unwrap();
    assert!(runtime.ext_enabled("subagents"));
    assert!(!runtime.ext_enabled("steer"));
    // Without opt-in nothing is written.
    fx.runtime
        .write_ext_notes(vec![("steer", "_jcode/steer_update", json!({}))])
        .await
        .unwrap();
    fx.rpc(json!({"jsonrpc":"2.0","id":5,"method":"_jcode/steer",
        "params":{"sessionId":"parent","prompt":[{"type":"text","text":"x"}]}}))
        .await;
    assert_eq!(
        fx.out().await["id"],
        5,
        "the steer error is the first frame"
    );
}

#[tokio::test]
async fn steer_without_a_running_prompt_asks_for_a_normal_prompt() {
    let mut fx = Fixture::new(&["steer"]).await;
    fx.steer(3).await;
    let reply = fx.out().await;
    assert_eq!(reply["error"]["code"], JSONRPC_SERVER_ERROR);
    assert_eq!(reply["error"]["data"]["jcode"]["kind"], "no_active_turn");
    fx.rpc(json!({"jsonrpc":"2.0","id":4,"method":"_jcode/steer",
        "params":{"sessionId":"nope","prompt":[{"type":"text","text":"x"}]}}))
        .await;
    assert_eq!(fx.out().await["error"]["code"], JSONRPC_INVALID_PARAMS);
    fx.rpc(json!({"jsonrpc":"2.0","id":6,"method":"_jcode/steer","params":{"sessionId":"parent"}}))
        .await;
    assert_eq!(fx.out().await["error"]["code"], JSONRPC_INVALID_PARAMS);
}

#[tokio::test]
async fn steer_injected_mid_turn_is_reported_before_the_prompt_ends() {
    let mut fx = Fixture::new(&["steer"]).await;
    fx.prompt_and_steer().await;
    fx.event(json!({"type":"soft_interrupt_injected","content":"also X","point":"C","client_ids":["s1"]}))
        .await;
    assert_eq!(steer_update(&fx.out().await), ("injected", Some("C")));
    fx.event(json!({"type":"done","id":1})).await;
    let result = fx.out().await;
    assert_eq!(
        (result["id"].clone(), result["result"]["stopReason"].clone()),
        (json!(10), json!("end_turn"))
    );
    // The prompt is over: a new steer must become a prompt instead.
    fx.steer(12).await;
    assert_eq!(
        fx.out().await["error"]["data"]["jcode"]["kind"],
        "no_active_turn"
    );
}

#[tokio::test]
async fn steer_that_missed_the_turn_runs_as_a_followup_turn_in_the_same_prompt() {
    let mut fx = Fixture::new(&["steer"]).await;
    fx.prompt_and_steer().await;
    fx.event(json!({"type":"done","id":1})).await;
    let Request::CancelSoftInterrupts { id, client_ids } = fx.request().await else {
        panic!("undelivered steer must be withdrawn first");
    };
    assert_eq!(client_ids, Some(vec!["s1".to_string()]));
    fx.event(
        json!({"type":"soft_interrupts_cancelled","id":id,"cancelled":["s1"],"not_queued":[]}),
    )
    .await;
    let Request::Message {
        id: followup,
        content,
        ..
    } = fx.request().await
    else {
        panic!("expected the follow-up turn");
    };
    assert_eq!(content, "also X");
    assert_eq!(steer_update(&fx.out().await), ("followup_turn", None));
    fx.event(json!({"type":"text_delta","text":"done X"})).await;
    let chunk = fx.out().await;
    assert_eq!(chunk["params"]["update"]["content"]["text"], "done X");
    fx.event(json!({"type":"done","id":followup})).await;
    assert_eq!(fx.out().await["result"]["stopReason"], "end_turn");
}

#[tokio::test]
async fn steer_that_started_an_idle_turn_keeps_the_prompt_open_until_that_turn_ends() {
    let mut fx = Fixture::new(&["steer"]).await;
    let steer_request = fx.prompt_and_steer().await;
    fx.event(json!({"type":"done","id":1})).await;
    let Request::CancelSoftInterrupts { id, .. } = fx.request().await else {
        panic!("expected cancel probe");
    };
    fx.event(json!({"type":"soft_interrupt_injected","content":"also X","point":"turn_start","client_ids":["s1"]}))
        .await;
    assert_eq!(
        steer_update(&fx.out().await),
        ("injected", Some("turn_start"))
    );
    fx.event(
        json!({"type":"soft_interrupts_cancelled","id":id,"cancelled":[],"not_queued":["s1"]}),
    )
    .await;
    fx.event(json!({"type":"text_delta","text":"steered"}))
        .await;
    assert_eq!(
        fx.out().await["params"]["update"]["content"]["text"],
        "steered"
    );
    fx.event(json!({"type":"done","id":steer_request})).await;
    assert_eq!(fx.out().await["result"]["stopReason"], "end_turn");
}

#[tokio::test]
async fn cancelled_prompt_withdraws_and_reports_undelivered_steers() {
    let mut fx = Fixture::new(&["steer"]).await;
    fx.prompt_and_steer().await;
    fx.rpc(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"parent"}}))
        .await;
    assert!(matches!(fx.request().await, Request::Cancel { .. }));
    fx.event(json!({"type":"error","id":1,"message":"interrupted"}))
        .await;
    assert!(matches!(
        fx.request().await,
        Request::CancelSoftInterrupts { client_ids: Some(ids), .. } if ids == ["s1"]
    ));
    assert_eq!(steer_update(&fx.out().await), ("cancelled", None));
    assert_eq!(fx.out().await["result"]["stopReason"], "cancelled");
}

#[tokio::test]
async fn usage_limit_error_carries_structured_data() {
    let mut fx = Fixture::new(&[]).await;
    fx.prompt().await;
    assert!(matches!(fx.request().await, Request::Message { id: 1, .. }));
    fx.event(json!({"type":"error","id":1,"message":"limit hit","retry_after_secs":60,"server_resumes":true}))
        .await;
    let error = fx.out().await["error"].clone();
    assert_eq!(error["message"], "limit hit");
    let data = &error["data"]["jcode"];
    assert_eq!(data["kind"], "usage_limit");
    assert_eq!(data["retryAfterSecs"], 60);
    assert_eq!(data["serverResumes"], true);
    assert!(data["resetsAt"].as_str().unwrap().ends_with('Z'));
    // A plain failure stays a plain error.
    fx.prompt().await;
    let Request::Message { id, .. } = fx.request().await else {
        panic!()
    };
    fx.event(json!({"type":"error","id":id,"message":"boom"}))
        .await;
    assert!(fx.out().await["error"].get("data").is_none());
}

#[tokio::test]
async fn notifications_flow_from_the_prompt_stream_only_when_opted_in() {
    let started = "**Background task started** `bg1` · `shell: sleep probe`";
    for opted in [true, false] {
        let mut fx = Fixture::new(if opted { &["background_tasks"] } else { &[] }).await;
        fx.prompt().await;
        assert!(matches!(fx.request().await, Request::Message { id: 1, .. }));
        fx.event(json!({"type":"notification","from_session":"jcode",
            "notification_type":{"kind":"message","scope":"background"},"message":started}))
            .await;
        fx.event(json!({"type":"done","id":1})).await;
        let first = fx.out().await;
        if opted {
            assert_eq!(first["method"], "_jcode/background_task");
            assert_eq!(
                first["params"],
                json!({"sessionId":"parent","taskId":"bg1","status":"running","kind":"command","label":"shell: sleep probe"})
            );
            assert_eq!(fx.out().await["result"]["stopReason"], "end_turn");
        } else {
            assert_eq!(first["result"]["stopReason"], "end_turn");
        }
    }
}

fn notification(message: String) -> ServerEvent {
    ServerEvent::Notification {
        from_session: "background_task".into(),
        from_name: None,
        notification_type: NotificationType::Message {
            scope: Some("background_task".into()),
            channel: None,
            tldr: None,
        },
        message,
    }
}

#[test]
fn background_task_progress_and_completion_are_structured() {
    use crate::bus::{
        BackgroundTaskCompleted, BackgroundTaskProgress, BackgroundTaskProgressEvent,
        BackgroundTaskProgressKind, BackgroundTaskProgressSource, BackgroundTaskStatus,
    };
    let ext = SessionExt::default();
    let progress =
        crate::message::format_background_task_progress_markdown(&BackgroundTaskProgressEvent {
            task_id: "bg2".into(),
            tool_name: "bash".into(),
            display_name: Some("cargo test".into()),
            session_id: "parent".into(),
            progress: BackgroundTaskProgress {
                kind: BackgroundTaskProgressKind::Determinate,
                percent: None,
                message: None,
                current: Some(3),
                total: Some(4),
                unit: Some("suites".into()),
                eta_seconds: None,
                updated_at: "now".into(),
                source: BackgroundTaskProgressSource::Reported,
            }
            .normalize(),
        });
    let notes = ext.observe("parent", &notification(progress));
    let params = &notes[0].2;
    assert_eq!(notes[0].1, "_jcode/background_task");
    assert_eq!(
        (
            &params["taskId"],
            &params["status"],
            &params["kind"],
            &params["label"]
        ),
        (
            &json!("bg2"),
            &json!("running"),
            &json!("command"),
            &json!("cargo test")
        )
    );
    assert_eq!(params["progress"]["percent"], 75.0);

    let done =
        crate::message::format_background_task_notification_markdown(&BackgroundTaskCompleted {
            task_id: "bg2".into(),
            tool_name: "bash".into(),
            display_name: Some("cargo test".into()),
            session_id: "parent".into(),
            status: BackgroundTaskStatus::Failed,
            exit_code: Some(101),
            output_preview: "error: 2 tests failed".into(),
            output_file: "/tmp/bg2.output".into(),
            duration_secs: 41.25,
            notify: true,
            wake: true,
        });
    let params = ext.observe("parent", &notification(done)).remove(0).2;
    assert_eq!(params["status"], "failed");
    assert_eq!(params["exitCode"], 101);
    assert_eq!(params["durationSecs"], 41.2);
    assert_eq!(params["failureSummary"], "error: 2 tests failed");
    assert_eq!(params["outputPreview"], "error: 2 tests failed");
    assert!(
        ext.observe("parent", &notification("plain peer message".into()))
            .is_empty()
    );
}

fn swarm(members: Value) -> ServerEvent {
    serde_json::from_value(json!({"type":"swarm_status","members":members})).unwrap()
}

#[test]
fn swarm_workers_become_subagents_and_unchanged_refreshes_are_dropped() {
    let ext = SessionExt::default();
    let worker = |status: &str, detail: &str| {
        json!({"session_id":"child","friendly_name":"fox","status":status,"detail":detail,
            "task_label":"Fix parser tests","role":"agent","report_back_to_session_id":"parent",
            "status_age_secs":3,"runtime":{"model":"gpt-5","provider":"openai","elapsed_secs":9}})
    };
    let others = [
        json!({"session_id":"parent","status":"running"}),
        json!({"session_id":"stranger","status":"running","report_back_to_session_id":"other"}),
    ];
    let snapshot = |worker: Value| {
        let mut members = vec![worker];
        members.extend(others.iter().cloned());
        swarm(Value::Array(members))
    };
    let notes = ext.observe("parent", &snapshot(worker("running", "cargo test")));
    assert_eq!(notes.len(), 1);
    assert_eq!(
        notes[0].2,
        json!({"sessionId":"parent","subagentId":"child","source":"swarm","childSessionId":"child",
            "title":"Fix parser tests","status":"running","rawStatus":"running","name":"fox",
            "progress":"cargo test","role":"agent","model":"gpt-5","provider":"openai"})
    );
    // Ages and elapsed time change every refresh; only lifecycle fields count.
    let mut aged = worker("running", "cargo test");
    aged["status_age_secs"] = json!(8);
    aged["runtime"]["elapsed_secs"] = json!(14);
    assert!(ext.observe("parent", &snapshot(aged)).is_empty());
    let done = ext.observe("parent", &snapshot(worker("completed", "all green")));
    assert_eq!(done[0].2["status"], "completed");
    assert_eq!(done[0].2["result"], "all green");
    assert!(done[0].2.get("progress").is_none());
    let crashed = ext.observe("parent", &snapshot(worker("crashed", "panic")));
    assert_eq!(crashed[0].2["status"], "failed");
}

#[test]
fn subagent_tool_calls_report_prompt_and_result() {
    let ext = SessionExt::default();
    let events = [
        ServerEvent::ToolStart {
            id: "t1".into(),
            name: "Task".into(),
        },
        ServerEvent::ToolStart {
            id: "t2".into(),
            name: "bash".into(),
        },
        ServerEvent::ToolInput {
            id: Some("t1".into()),
            delta: r#"{"description":"Explore auth","prompt":"find login","#.into(),
        },
        ServerEvent::ToolInput {
            id: Some("t1".into()),
            delta: r#""subagent_type":"Explore"}"#.into(),
        },
        ServerEvent::ToolExec {
            id: "t2".into(),
            name: "bash".into(),
        },
    ];
    for event in &events {
        assert!(ext.observe("parent", event).is_empty());
    }
    let started = ext.observe(
        "parent",
        &ServerEvent::ToolExec {
            id: "t1".into(),
            name: "Task".into(),
        },
    );
    assert_eq!(
        started[0].2,
        json!({"sessionId":"parent","subagentId":"t1","source":"tool","toolName":"Task",
            "parentToolCallId":"t1","title":"Explore auth","status":"running",
            "prompt":"find login","agentType":"Explore"})
    );
    let done = ext.observe(
        "parent",
        &ServerEvent::ToolDone {
            id: "t1".into(),
            name: "Task".into(),
            output: "login is in auth.rs".into(),
            error: None,
        },
    );
    assert_eq!(done[0].2["status"], "completed");
    assert_eq!(done[0].2["result"], "login is in auth.rs");
    let failed_bash = ServerEvent::ToolDone {
        id: "t2".into(),
        name: "bash".into(),
        output: String::new(),
        error: Some("exit 1".into()),
    };
    assert!(ext.observe("parent", &failed_bash).is_empty());
}

#[test]
fn account_usage_maps_to_usage_windows() {
    let snapshot = AccountUsageSnapshot {
        additional_windows: vec![crate::protocol::AccountUsageWindow {
            label: "Opus / month".into(),
            usage_ratio: 0.61,
            resets_at: Some("2099-01-01T00:00:00Z".into()),
        }],
        label: "work".into(),
        email: Some("me@example.com".into()),
        exhausted: false,
        primary_label: None,
        five_hour_ratio: Some(0.35),
        secondary_label: Some("7d".into()),
        seven_day_ratio: Some(0.125),
        resets_at: Some("2099-01-01T05:00:00Z".into()),
        error: None,
        banked_resets: None,
        banked_expires_at: None,
        banked_next_at: None,
    };
    let usage = account_usage(&ServerEvent::AccountUsage {
        id: 1,
        anthropic: vec![snapshot],
        openai: Vec::new(),
        recoveries: Vec::new(),
        cli_accounts: vec![jcode_provider_core::cli_usage::CliAccountUsage {
            provider: "anthropic".into(),
            label: "Claude Code".into(),
            exhausted: false,
            checked_at: "2099-01-01T00:00:00Z".into(),
            windows: vec![jcode_provider_core::cli_usage::CliUsageWindow {
                id: "five_hour".into(),
                kind: "session".into(),
                label: "5h".into(),
                used_percent: 79.0,
                resets_at: Some("2099-01-01T05:00:00Z".into()),
                window_duration_mins: Some(300),
            }],
        }],
    })
    .unwrap();
    assert!(usage["checkedAt"].as_str().unwrap().ends_with('Z'));
    assert_eq!(
        usage["accounts"],
        json!([{"provider":"anthropic","label":"work","email":"me@example.com","exhausted":false,
            "error":null,"windows":[
                {"id":"primary","kind":"session","windowDurationMins":300,"label":"5h",
                    "usedPercent":35.0,"resetsAt":"2099-01-01T05:00:00Z"},
                {"id":"secondary","kind":"weekly","windowDurationMins":10080,"label":"7d",
                    "usedPercent":12.5},
                {"id":"Opus / month","kind":"monthly","label":"Opus / month","usedPercent":61.0,
                    "resetsAt":"2099-01-01T00:00:00Z"}]},
            {"provider":"anthropic","label":"Claude Code","exhausted":false,
                "checkedAt":"2099-01-01T00:00:00Z","windows":[
                {"id":"five_hour","kind":"session","label":"5h","usedPercent":79.0,
                    "resetsAt":"2099-01-01T05:00:00Z","windowDurationMins":300}]}])
    );
    assert!(account_usage(&ServerEvent::Done { id: 1 }).is_none());
}

impl Fixture {
    /// The between-turn reader that session/new starts.
    fn read_between_turns(&self) {
        self.runtime.spawn_idle_events(self.session.clone());
    }
}

#[tokio::test]
async fn steer_gets_its_reply_and_one_update_while_the_idle_reader_runs() {
    let mut fx = Fixture::new(&["steer"]).await;
    fx.read_between_turns();
    fx.prompt_and_steer().await;
    fx.event(json!({"type":"soft_interrupt_injected","content":"also X","point":"C","client_ids":["s1"]}))
        .await;
    assert_eq!(steer_update(&fx.out().await), ("injected", Some("C")));
    fx.event(json!({"type":"done","id":1})).await;
    assert_eq!(fx.out().await["result"]["stopReason"], "end_turn");
    // The idle reader takes over; the delivered steer is never reported again.
    fx.event(json!({"type":"soft_interrupt_injected","content":"also X","point":"C","client_ids":["s1"]}))
        .await;
    fx.event(json!({"type":"text_delta","text":"after"})).await;
    assert_eq!(
        fx.out().await["params"]["update"]["content"]["text"],
        "after"
    );
}

#[tokio::test]
async fn steer_landing_after_its_prompt_failed_is_reported_between_turns() {
    let mut fx = Fixture::new(&["steer"]).await;
    fx.read_between_turns();
    fx.prompt_and_steer().await;
    // The prompt stops reading on a broken frame; its steer is still queued.
    fx.events.write_all(b"not json\n").await.unwrap();
    assert!(fx.out().await.get("error").is_some());
    fx.event(json!({"type":"soft_interrupt_injected","content":"also X","point":"D","client_ids":["s1"]}))
        .await;
    assert_eq!(steer_update(&fx.out().await), ("injected", Some("D")));
}

#[tokio::test]
async fn subagent_and_background_notes_flow_between_turns() {
    let mut fx = Fixture::new(&["subagents", "background_tasks"]).await;
    fx.read_between_turns();
    let started = "**Background task started** `bg1` · `shell: sleep probe`";
    fx.event(json!({"type":"notification","from_session":"jcode",
        "notification_type":{"kind":"message","scope":"background"},"message":started}))
        .await;
    let task = fx.out().await;
    assert_eq!(task["method"], "_jcode/background_task");
    assert_eq!(task["params"]["taskId"], "bg1");

    // Claude Code names it `Agent`; the mapper and the subagent note agree on the id.
    fx.event(json!({"type":"tool_start","id":"toolu_7","name":"Agent"}))
        .await;
    let call = fx.out().await;
    assert_eq!(call["params"]["update"]["sessionUpdate"], "tool_call");
    assert_eq!(call["params"]["update"]["title"], "Running subagent");
    fx.event(json!({"type":"tool_input","id":"toolu_7","delta":r#"{"description":"Explore auth","prompt":"find login"}"#}))
        .await;
    fx.out().await;
    fx.event(json!({"type":"tool_exec","id":"toolu_7","name":"Agent"}))
        .await;
    let subagent = fx.out().await;
    assert_eq!(subagent["method"], "_jcode/subagent");
    assert_eq!(subagent["params"]["status"], "running");
    assert_eq!(
        subagent["params"]["parentToolCallId"],
        call["params"]["update"]["toolCallId"]
    );
}

#[test]
fn subagent_tool_names_match_the_event_mapper_ignoring_case() {
    let ext = SessionExt::default();
    for name in ["task", "AGENT", "Subagent"] {
        let id = format!("call-{name}");
        let start = ServerEvent::ToolStart {
            id: id.clone(),
            name: name.into(),
        };
        let mut mapper = EventMapper::new("parent".into(), AcpProfile::Standard);
        assert_eq!(mapper.map_event(start.clone())[0]["toolCallId"], id);
        ext.observe("parent", &start);
        let exec = ServerEvent::ToolExec {
            id: id.clone(),
            name: name.into(),
        };
        assert_eq!(ext.observe("parent", &exec)[0].2["parentToolCallId"], id);
    }
}

#[tokio::test]
async fn account_usage_answers_while_the_idle_reader_runs() {
    let _env = crate::storage::lock_test_env();
    struct RestoreSocket(Option<std::ffi::OsString>);
    impl Drop for RestoreSocket {
        fn drop(&mut self) {
            match &self.0 {
                Some(socket) => crate::env::set_var("JCODE_SOCKET", socket),
                None => crate::env::remove_var("JCODE_SOCKET"),
            }
        }
    }
    let _restore = RestoreSocket(std::env::var_os("JCODE_SOCKET"));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("usage.sock");
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    crate::env::set_var("JCODE_SOCKET", &path);
    // A one-shot daemon connection answers; the session's own socket is not read.
    let daemon = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut line = String::new();
        BufReader::new(read).read_line(&mut line).await.unwrap();
        assert!(line.contains("account_usage"), "{line}");
        let usage = ServerEvent::AccountUsage {
            id: 1,
            anthropic: Vec::new(),
            openai: Vec::new(),
            recoveries: Vec::new(),
            cli_accounts: vec![jcode_provider_core::cli_usage::CliAccountUsage {
                provider: "anthropic".into(),
                label: "Claude Code".into(),
                exhausted: false,
                checked_at: "2099-01-01T00:00:00Z".into(),
                windows: Vec::new(),
            }],
        };
        let reply = format!("{}\n", serde_json::to_string(&usage).unwrap());
        write.write_all(reply.as_bytes()).await.unwrap();
    });
    let mut fx = Fixture::new(&["usage"]).await;
    fx.read_between_turns();
    fx.rpc(json!({"jsonrpc":"2.0","id":5,"method":"_jcode/account_usage","params":{}}))
        .await;
    let reply = fx.out().await;
    assert_eq!(reply["id"], 5);
    assert_eq!(reply["result"]["accounts"][0]["label"], "Claude Code");
    daemon.await.unwrap();
}

#[tokio::test]
async fn plan_mode_followup_turn_keeps_the_plan_reminder() {
    let mut fx = Fixture::new(&["steer"]).await;
    fx.session.ui_state.lock().await.planning_mode = true;
    fx.prompt_and_steer().await;
    fx.event(json!({"type":"done","id":1})).await;
    let Request::CancelSoftInterrupts { id, .. } = fx.request().await else {
        panic!("undelivered steer must be withdrawn first");
    };
    fx.event(
        json!({"type":"soft_interrupts_cancelled","id":id,"cancelled":["s1"],"not_queued":[]}),
    )
    .await;
    let Request::Message {
        system_reminder, ..
    } = fx.request().await
    else {
        panic!("expected the follow-up turn");
    };
    assert_eq!(system_reminder.as_deref(), Some(PLAN_MODE_REMINDER));
}
