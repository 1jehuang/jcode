use super::*;
use crate::gateway::*;
use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Notify;

mod phone;

const ID: &str = "session_finch_1770000000000_cafe000000000000";
const FIRST: &str = "13a99a7b-1aac-44bd-aa55-2573df6c6281";
const SECOND: &str = "a57c7591-f4e0-45ab-bc30-1c5af41f2092";
const THIRD: &str = "0d360dbe-10c3-4cdd-9904-38a3852a935c";
const POST: &str = "/v1/mobile/native-turn";

mod long_gap;

#[cfg(target_os = "linux")]
mod phone_owner;

struct Fixture {
    _root: tempfile::TempDir,
    gateway: ServerlessGateway,
    handlers: GatewayHandlers,
    signer: TenantGrantSigner,
    client: Client,
    calls: Arc<AtomicUsize>,
    started: Arc<Notify>,
    finish: Arc<Notify>,
}

impl Fixture {
    async fn start() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let signer = TenantGrantSigner::new(SecretString::new("continuity"));
        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let started = Arc::new(Notify::new());
        let finish = Arc::new(Notify::new());
        let (entered, release) = (started.clone(), finish.clone());
        let handlers = GatewayHandlers {
            admin_token: Some(SecretString::new("drain-test")),
            mobile_models: Some(|_| vec![]),
            account_verifier: Some(Arc::new(|token| {
                Box::pin(async move {
                    ensure!(token == "owner" || token == "other");
                    TenantId::remote(&token)
                })
            })),
            turn_executor: Some(Arc::new(move |ctx, id, request| {
                let (entered, release) = (entered.clone(), release.clone());
                count.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    ensure!(id == ID && ctx.tenant_id().as_key() == "owner");
                    let mut context = request.context.unwrap();
                    if request.prompt == "tools" {
                        let report = live_event_reporter().unwrap();
                        report(LiveTurnEvent::Text {
                            text: "Checking".into(),
                        });
                        report(LiveTurnEvent::Text {
                            text: " now.".into(),
                        });
                        report(LiveTurnEvent::Reasoning {
                            text: "private thought".into(),
                        });
                        for (id, name) in [("one", "read"), ("two", "bash")] {
                            report(LiveTurnEvent::ToolStart {
                                id: id.into(),
                                name: name.into(),
                            });
                            report(LiveTurnEvent::ToolInput {
                                id: Some(id.into()),
                                delta: r#"{"command":"private arguments","int"#.into(),
                            });
                        }
                        report(LiveTurnEvent::ToolInput {
                            id: Some("one".into()),
                            delta: r#"ent":"Read the report"}"#.into(),
                        });
                        report(LiveTurnEvent::ToolExec { id: "one".into() });
                        entered.notify_one();
                        release.notified().await;
                        report(LiveTurnEvent::ToolInput {
                            id: Some("two".into()),
                            delta: r#"ent":"Run the tests","env":"private"}"#.into(),
                        });
                        entered.notify_one();
                        release.notified().await;
                        report(LiveTurnEvent::ToolExec { id: "two".into() });
                        for (id, is_error) in [("two", true), ("one", false)] {
                            report(LiveTurnEvent::ToolDone {
                                id: id.into(),
                                output: "private output".into(),
                                is_error,
                            });
                        }
                        entered.notify_one();
                        release.notified().await;
                        report(LiveTurnEvent::Text {
                            text: "Continuing.".into(),
                        });
                        entered.notify_one();
                        release.notified().await;
                        ensure!(
                            !cancellation::current_progress()
                                .unwrap()
                                .snapshot()
                                .delivery_lost
                        );
                    }
                    if request.prompt == "moving" {
                        if let Some(state) = handoff::take_resume() {
                            ensure!(state == json!({"completed": 1}));
                            live_event_reporter().unwrap()(LiveTurnEvent::Text {
                                text: "resuming".into(),
                            });
                            entered.notify_one();
                            release.notified().await;
                        } else {
                            entered.notify_one();
                            release.notified().await;
                            ensure!(handoff::yield_state(json!({"completed": 1})));
                        }
                    }
                    if let Some(kind) = request.prompt.strip_prefix("cleanup-") {
                        let error = match kind {
                            "tool" => anyhow::Error::new(
                                jcode_tool_types::UnknownToolOutcome::new("private tool detail"),
                            ),
                            "inference" => anyhow::anyhow!(
                                "hosted turn outcome unknown: private inference detail"
                            )
                            .context("hosted turn not replayable"),
                            _ => anyhow::anyhow!("hosted turn not replayable: out of quota"),
                        };
                        // Stop after the failure is known but before the event drain finishes.
                        let report = LiveTurnProgress::failure_reporter().unwrap();
                        tokio::spawn(async move {
                            report(&error);
                        })
                        .await?;
                        entered.notify_one();
                        return std::future::pending().await;
                    }
                    if matches!(request.prompt.as_str(), "follow" | "local-follow") {
                        let report = live_event_reporter().unwrap();
                        report(LiveTurnEvent::Reasoning {
                            text: "private".into(),
                        });
                        report(LiveTurnEvent::Text {
                            text: "still working".into(),
                        });
                        report(LiveTurnEvent::ToolStart {
                            id: "check".into(),
                            name: "read".into(),
                        });
                        report(LiveTurnEvent::ToolInput {
                            id: Some("check".into()),
                            delta: r#"{"intent":"Check the map","path":"private arguments"}"#
                                .into(),
                        });
                        report(LiveTurnEvent::ToolExec { id: "check".into() });
                        if request.prompt == "follow" {
                            // Exceeds the live relay limit. The peer must preserve
                            // the original UTF-8 size without sending the result.
                            report(LiveTurnEvent::ToolDone {
                                id: "other".into(),
                                output: "private界".repeat(8000),
                                is_error: false,
                            });
                        }
                        let mut inbox = live_interleave_receiver().unwrap();
                        entered.notify_one();
                        let messages = inbox.recv().await;
                        ensure!(messages.len() == 1 && messages[0].content == "new input");
                        report(LiveTurnEvent::Interleaved {
                            content: messages[0].content.clone(),
                            display_role: messages[0].display_role.clone(),
                            client_ids: messages[0].client_id.clone().into_iter().collect(),
                        });
                        release.notified().await;
                        ensure!(live_interleave_taker().unwrap()().is_empty());
                        if request.prompt == "local-follow" {
                            ensure!(
                                !cancellation::current_progress()
                                    .unwrap()
                                    .snapshot()
                                    .delivery_lost
                            );
                        }
                    }
                    if request.prompt == "pause" {
                        let report = live_event_reporter().unwrap();
                        report(LiveTurnEvent::Reasoning {
                            text: "private-reasoning".into(),
                        });
                        report(LiveTurnEvent::Text {
                            text: "still working".into(),
                        });
                        entered.notify_one();
                        release.notified().await;
                    }
                    if request.prompt == "lost" {
                        return Err(anyhow::Error::new(
                            jcode_tool_types::UnknownToolOutcome::new("lost receipt"),
                        ));
                    }
                    if request.prompt == "fail" {
                        anyhow::bail!("ordinary failure");
                    }
                    if request.prompt == "lost-inference" {
                        return Err(anyhow::anyhow!("execution worker disconnected")
                            .context("hosted turn outcome unknown: inference worker disconnected or silent")
                            .context("hosted turn not replayable"));
                    }
                    if request.prompt == "phone" {
                        let workspace = ctx.mobile_workspace(&id).unwrap();
                        ensure!(workspace.mobile_id().is_none() && workspace.is_live());
                        ensure!(ctx.execution_scope(&id) != ctx.tenant_id().session_key(&id));
                        ensure!(
                            context.system.is_none() && context.submitting_client_env.is_none()
                        );
                        ensure!(context.tool_scope == Some(ToolScope::Only(vec![])));
                        ensure!(
                            context.history.len() == 2
                                && context.history[1]["content"][0]["text"] == "done on gateway"
                        );
                    }
                    if request.prompt == "return" {
                        ensure!(ctx.mobile_workspace(&id).is_none());
                        ensure!(context.history.len() == 5);
                        ensure!(context.history[0]["content"][0]["text"] == "hello");
                        ensure!(context.history[4]["content"][0]["text"] == "local addition");
                    }
                    context.history.push(context.current_message.take().unwrap_or_else(|| json!({"role":"user", "content":[{"type":"text","text":request.prompt}]})));
                    if request.prompt == "failed-check" {
                        context.history.push(json!({"role":"assistant", "content":[
                            {"type":"tool_use", "id":"x", "name":"edit", "input":{"intent":"Check file"}}
                        ]}));
                        context.history.push(json!({"role":"user", "content":[
                            {"type":"tool_result", "tool_use_id":"x", "is_error":true, "content":"Not applied"}
                        ]}));
                    }
                    context.history.push(json!({"role":"assistant", "content":[{"type":"text","text":"done on gateway"}]}));
                    Ok(TurnResult {
                        context: Some(context),
                        response: "done on gateway".into(),
                        served_account: None,
                        usage: None,
                    })
                })
            })),
            ..Default::default()
        };
        let gateway = ServerlessGateway::start_with_handlers(
            "127.0.0.1:0".parse()?,
            root.path().into(),
            "unused".into(),
            signer.clone(),
            handlers.clone(),
        )
        .await?;
        Ok(Self {
            _root: root,
            gateway,
            handlers,
            signer,
            client: Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(5))
                .build()?,
            calls,
            started,
            finish,
        })
    }
    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.gateway.addr())
    }
    fn grant(&self, tenant: &str, provider: &str) -> SecretString {
        self.signer
            .issue(&TenantId::remote(tenant).unwrap(), provider, 600)
    }
    fn read(&self, id: &str) -> RequestBuilder {
        self.client
            .get(self.url(&format!("/v1/sessions/{id}/continuity")))
    }
    fn view(&self) -> RequestBuilder {
        self.read(ID)
            .header(GRANT_HEADER, self.grant("owner", "anthropic").expose())
            .header("x-jcode-continuity-view", "mobile")
    }
    fn phone(&self, turn: &str, revision: &str) -> RequestBuilder {
        self.client
            .post(self.url(POST))
            .header(GRANT_HEADER, self.grant("owner", "anthropic").expose())
            .header(CAPABILITIES_HEADER, CAP_NATIVE_CONTINUITY_V1)
            .header(TURN_ID_HEADER, turn)
            .bearer_auth("owner")
            .json(&json!({"session_id":ID,"content":"phone","revision":revision}))
    }
    fn desktop(&self, turn: &str, prompt: &str) -> RequestBuilder {
        self.client.post(self.url(&format!("/v1/sessions/{ID}/turn")))
            .header(GRANT_HEADER,self.grant("owner","anthropic").expose())
            .header(TURN_ID_HEADER,turn)
            .json(&json!({"provider":"anthropic", "prompt":prompt, "context":{
                "system":"desktop-private-policy", "submitting_client_env":"laptop", "tool_scope":{"only":[]}}}))
    }
    fn fresh(&self, turn: &str, after: &str, revision: Option<&str>) -> RequestBuilder {
        self.phone(turn, FIRST).json(&json!({
            "session_id":ID, "revision":revision, "after_turn_id":after,
            "content":if revision.is_some() {"phone"} else {"new question"}
        }))
    }
    async fn wait_for(&self, state: &str) -> Result<Value> {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let response = self.view().send().await?;
                if response.status() == 200 {
                    let data: Value = response.json().await?;
                    if data["state"] == state {
                        return Ok(data);
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?
    }
}

#[tokio::test]
async fn abandoned_desktop_attempt_requires_review_and_never_replays() -> Result<()> {
    let f = Fixture::start().await?;
    let root = f._root.path().join("tenants/owner");
    let path = root.join(format!("sessions/{ID}.checkpoint.json"));
    let lock = root.join(format!("handoffs/{ID}.lock"));
    let handoff = root.join(format!("handoffs/{ID}.json"));
    let view = || async {
        f.read(ID)
            .header(GRANT_HEADER, f.grant("owner", "anthropic").expose())
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await
    };
    // A first native request with no final result and no boot authorization.
    assert_eq!(f.desktop(FIRST, "lost").send().await?.status(), 409);
    let mut cp: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    cp.as_object_mut().unwrap().remove("continuity");
    cp["unfinished"] = json!(true);
    cp["pending_turn_id"] = json!(FIRST);
    let write = |value: &Value| std::fs::write(&path, value.to_string());
    write(&cp)?;
    let owner = std::fs::File::open(&lock)?;
    owner.try_lock()?;
    assert_eq!(view().await?["active_turn_id"], FIRST);
    assert_eq!(f.fresh(SECOND, FIRST, None).send().await?.status(), 409);
    owner.unlock()?;
    std::fs::write(&handoff, b"{}")?;
    assert_eq!(view().await?["reason"], "handoff");
    assert!(f.wait_for("blocked").await?.get("after_turn_id").is_none());
    std::fs::remove_file(&handoff)?;
    for (key, value) in [
        ("pending_dispatch", json!(SECOND)),
        ("grant_provider", json!("anthropic")),
        ("recent_attempt_ids", json!([])),
        ("recent_attempt_ids", json!([FIRST, SECOND])),
        ("provider", json!("worker")),
        (
            "continuity",
            json!({"turn_id":SECOND,"outcome":"executing"}),
        ),
    ] {
        let mut unsafe_cp = cp.clone();
        unsafe_cp[key] = value;
        write(&unsafe_cp)?;
        let body = view().await?;
        assert_eq!(body["reason"], "interrupted", "{key}");
        assert!(body.get("failed_turn_id").is_none());
        assert!(f.wait_for("blocked").await?.get("after_turn_id").is_none());
        assert_eq!(f.fresh(SECOND, FIRST, None).send().await?.status(), 409);
    }
    // Both native formats occur in production. An execution seal has
    // already consumed the queue slot; neither form is a result.
    let mut sealed = cp.clone();
    sealed.as_object_mut().unwrap().remove("pending_turn_id");
    sealed["continuity"] = json!({"turn_id":FIRST,"outcome":"executing"});
    for record in [cp, sealed] {
        write(&record)?;
        for _ in 0..2 {
            let body = view().await?;
            assert_eq!(body["state"], "blocked");
            assert_eq!(body["reason"], "unknown_outcome");
            assert_eq!(body["failed_turn_id"], FIRST);
            assert_eq!(body["committed"], json!([]));
        }
        let phone = f.wait_for("blocked").await?;
        assert_eq!(phone["reason"], "interrupted");
        assert_eq!(phone["after_turn_id"], FIRST);
        assert_eq!(std::fs::read_to_string(&path)?, record.to_string());
        assert_eq!(f.desktop(FIRST, "duplicate").send().await?.status(), 409);
    }
    assert_eq!(f.calls.load(Ordering::SeqCst), 1);
    assert_eq!(f.fresh(SECOND, FIRST, None).send().await?.status(), 202);
    let ready = f.wait_for("ready").await?;
    assert_eq!(ready["revision"], SECOND);
    assert_eq!(ready["history"]["messages"][0]["content"], "new question");
    assert_eq!(ready["history"]["messages"].as_array().unwrap().len(), 2);
    assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    Ok(())
}

#[tokio::test]
async fn lost_owner_after_a_commit_only_allows_new_input_on_the_exact_pair() -> Result<()> {
    let f = Fixture::start().await?;
    f.desktop(FIRST, "hello").send().await?.error_for_status()?;
    assert_eq!(f.desktop(SECOND, "lost").send().await?.status(), 409);
    // Simulate the process disappearing after dispatch, before it wrote a seal.
    let path = f
        ._root
        .path()
        .join(format!("tenants/owner/sessions/{ID}.checkpoint.json"));
    let mut cp: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    cp.as_object_mut().unwrap().remove("continuity");
    cp["unfinished"] = json!(true);
    cp["pending_turn_id"] = json!(SECOND);
    std::fs::write(&path, cp.to_string())?;
    let phone = f.wait_for("blocked").await?;
    assert_eq!(phone["reason"], "interrupted");
    assert_eq!(phone["revision"], FIRST);
    assert_eq!(phone["after_turn_id"], SECOND);
    assert!(phone.get("failed_turn_id").is_none());
    assert_eq!(f.phone(THIRD, FIRST).send().await?.status(), 409);
    assert_eq!(
        f.fresh(THIRD, FIRST, Some(FIRST)).send().await?.status(),
        409
    );
    assert_eq!(
        f.fresh(SECOND, SECOND, Some(FIRST)).send().await?.status(),
        409
    );
    assert_eq!(std::fs::read_to_string(&path)?, cp.to_string());
    assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    // The fixture checks the prior committed pair and rejects any failed input.
    assert_eq!(
        f.fresh(THIRD, SECOND, Some(FIRST)).send().await?.status(),
        202
    );
    let ready = f.wait_for("ready").await?;
    assert_eq!(ready["revision"], THIRD);
    assert_eq!(ready["history"]["messages"].as_array().unwrap().len(), 4);
    assert_eq!(f.desktop(SECOND, "lost").send().await?.status(), 409);
    assert_eq!(f.calls.load(Ordering::SeqCst), 3);
    Ok(())
}

#[tokio::test]
async fn a_committed_answer_beats_an_unfinished_checkpoint_after_crash() -> Result<()> {
    let f = Fixture::start().await?;
    assert_eq!(f.desktop(FIRST, "hello").send().await?.status(), 200);
    let path = f
        ._root
        .path()
        .join(format!("tenants/owner/sessions/{ID}.checkpoint.json"));
    let mut cp: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    cp["unfinished"] = json!(true);
    cp["continuity"]["outcome"] = json!("executing");
    std::fs::write(&path, cp.to_string())?;
    let view: Value = f
        .read(ID)
        .header(GRANT_HEADER, f.grant("owner", "anthropic").expose())
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(view["revision"], FIRST);
    assert_eq!(view["committed"][0]["turn_id"], FIRST);
    assert!(view.get("failed_turn_id").is_none());
    assert_eq!(f.calls.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn observes_same_turn_after_stream_loss_without_replay() -> Result<()> {
    let f = Fixture::start().await?;
    assert_eq!(f.view().send().await?.status(), 404);
    let stream = f
        .desktop(FIRST, "pause")
        .header(STREAM_TURN_HEADER, "1")
        .send()
        .await?
        .error_for_status()?;
    tokio::time::timeout(Duration::from_secs(3), f.started.notified()).await?;
    drop(stream);
    let view = f.wait_for("active").await?;
    assert_eq!(view["active_turn_id"], FIRST);
    assert_eq!(view["session_id"], ID);
    assert_eq!(view["history"]["session_id"], ID);
    assert_eq!(view["history"]["messages"][0]["content"], "pause");
    assert_eq!(view["history"]["messages"][1]["content"], "still working");
    assert!(!view.to_string().contains("private"));
    let cached: Value = f
        .view()
        .header("x-jcode-continuity-known", view["cursor"].as_str().unwrap())
        .send()
        .await?
        .json()
        .await?;
    assert!(view["active_turn_started_at_ms"].as_u64().unwrap() > 1_000_000_000_000);
    assert_eq!(
        cached["active_turn_started_at_ms"],
        view["active_turn_started_at_ms"]
    );
    assert_eq!(cached["cursor"], view["cursor"]);
    assert!(cached.get("history").is_none());
    f.finish.notify_one();
    let final_view = f.wait_for("ready").await?;
    assert!(final_view.get("active_turn_started_at_ms").is_none());
    assert_ne!(final_view["cursor"], view["cursor"]);
    assert_eq!(final_view["revision"], FIRST);
    assert_eq!(
        final_view["history"]["messages"][1]["content"],
        "done on gateway"
    );
    let url = f.url(&format!("/v1/sessions/{ID}"));
    let grant = f.grant("owner", "anthropic");
    let raw: Value = f
        .client
        .get(&url)
        .header(GRANT_HEADER, grant.expose())
        .send()
        .await?
        .json()
        .await?;
    assert!(raw.get("native_commits").is_none());
    assert_eq!(
        f.client
            .put(url)
            .header(GRANT_HEADER, grant.expose())
            .json(&raw)
            .send()
            .await?
            .status(),
        409
    );
    let desktop: Value = f
        .read(ID)
        .header(GRANT_HEADER, grant.expose())
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(
        desktop["committed"],
        json!([{"turn_id":FIRST,"mobile":false,"prompt":"pause","response":"done on gateway"}])
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn tool_details_are_only_negotiated_on_mobile_history_reads() -> Result<()> {
    let f = Fixture::start().await?;
    for header in ["x-jcode-phone-tool-intents", "x-jcode-phone-tool-metrics"] {
        for invalid in [
            f.read(ID).header(header, "1"),
            f.view().header(header, "1").header(header, "1"),
            f.view().header(header, "other"),
            f.client
                .get(f.url(&format!("/v1/sessions/{ID}/turns/{FIRST}/progress")))
                .header("x-jcode-continuity-view", "mobile")
                .header(header, "1"),
        ] {
            assert_eq!(invalid.send().await?.status(), 400);
        }
        assert_eq!(
            f.read(ID)
                .header("x-jcode-continuity-view", "mobile")
                .header(header, "1")
                .send()
                .await?
                .status(),
            401
        );
        assert_eq!(f.calls.load(Ordering::SeqCst), 0);
    }
    Ok(())
}

#[tokio::test]
async fn mobile_keeps_the_failure_glyph_on_reopening_a_committed_turn() -> Result<()> {
    let f = Fixture::start().await?;
    f.desktop(FIRST, "failed-check")
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    let legacy = f.wait_for("ready").await?;
    let saved = &legacy["history"]["messages"][1];
    assert_eq!(saved["role"], "tool");
    let current: Value = f
        .view()
        .header("x-jcode-phone-tool-metrics", "1")
        .header(
            "x-jcode-continuity-known",
            legacy["cursor"].as_str().unwrap(),
        )
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let mut expected = saved.clone();
    expected["role"] = "tool_error".into();
    assert_eq!(current["history"]["messages"][1], expected);
    assert_eq!(
        current["history"]["messages"][2]["content"],
        "done on gateway"
    );
    Ok(())
}

#[tokio::test]
async fn mobile_follows_tools_in_place_before_a_native_turn_finishes() -> Result<()> {
    let f = Fixture::start().await?;
    let stream = f
        .desktop(FIRST, "tools")
        .header(STREAM_TURN_HEADER, "1")
        .send()
        .await?
        .error_for_status()?;
    let started = || tokio::time::timeout(Duration::from_secs(3), f.started.notified());
    started().await?;
    let active = f.wait_for("active").await?;
    let messages = &active["history"]["messages"];
    assert_eq!(messages[1]["content"], "Checking now.");
    assert_eq!(
        messages[2],
        json!({"role":"tool_running", "content":"", "tool":{"id":"one","name":"read"}})
    );
    assert_eq!(
        messages[3],
        json!({"role":"tool_start", "content":"", "tool":{"id":"two","name":"bash"}})
    );
    assert!(!active.to_string().contains("private"));
    let read = || {
        f.view().header(
            "x-jcode-continuity-known",
            active["cursor"].as_str().unwrap(),
        )
    };
    let same: Value = read().send().await?.error_for_status()?.json().await?;
    assert!(same.get("history").is_none());
    // Opting in must revalidate an older app's cursor, even mid-call.
    let detailed = |cursor: &Value| {
        f.view()
            .header("x-jcode-phone-tool-intents", "1")
            .header("x-jcode-continuity-known", cursor.as_str().unwrap())
    };
    let first: Value = detailed(&active["cursor"])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let tools = &first["history"]["messages"];
    assert_eq!(tools[2]["role"], "tool_running");
    assert_eq!(
        tools[2]["tool"]["input"],
        json!({"intent":"Read the report"})
    );
    assert_eq!(tools[3], messages[3]); // The second JSON object is incomplete.
    assert!(!first.to_string().contains("private"));
    let with_metrics = |cursor: &Value| detailed(cursor).header("x-jcode-phone-tool-metrics", "1");
    let running: Value = with_metrics(&first["cursor"])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(
        running["history"], first["history"],
        "inputs never count as output"
    );
    f.finish.notify_one();
    started().await?;
    // Only the intent changed. The legacy cursor remains valid.
    let same: Value = read().send().await?.error_for_status()?.json().await?;
    assert!(same.get("history").is_none());
    let preparing: Value = detailed(&first["cursor"])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let cards = &preparing["history"]["messages"];
    assert_eq!(cards[2], tools[2]);
    assert_eq!(cards[3]["role"], "tool_start");
    assert_eq!(cards[3]["tool"]["input"], json!({"intent":"Run the tests"}));
    assert!(!preparing.to_string().contains("private"));
    let hit: Value = detailed(&preparing["cursor"])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(hit.get("history").is_none());
    f.finish.notify_one();
    started().await?;
    let next: Value = read().send().await?.error_for_status()?.json().await?;
    assert_eq!(next["state"], "active");
    assert_ne!(next["cursor"], active["cursor"]);
    let rows = next["history"]["messages"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[2]["tool"], messages[2]["tool"]);
    assert_eq!(rows[2]["role"], "tool");
    assert_eq!(rows[3]["tool"], messages[3]["tool"]);
    assert_eq!(rows[3]["role"], "tool_failed");
    assert!(!next.to_string().contains("private"));
    let done: Value = detailed(&preparing["cursor"])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    for (index, role) in [(2, "tool_succeeded"), (3, "tool_failed")] {
        let row = &done["history"]["messages"][index];
        assert_eq!(row["role"], role);
        assert_eq!(row["tool"], cards[index]["tool"]);
        assert_eq!(row["content"], "");
    }
    assert!(!done.to_string().contains("private"));
    let results: Value = with_metrics(&done["cursor"])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let mut expected = done["history"].clone();
    for index in [2, 3] {
        expected["messages"][index]["tool"]["input"]["output_bytes"] =
            json!("private output".len());
    }
    assert_eq!(results["history"], expected);
    assert!(!results.to_string().contains("private"));
    let hit: Value = with_metrics(&results["cursor"])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(hit.get("history").is_none());
    assert_eq!(f.wait_for("active").await?["history"], next["history"]);
    f.finish.notify_one();
    started().await?;
    let continuing = f.wait_for("active").await?;
    let continued = continuing["history"]["messages"].as_array().unwrap();
    assert_eq!(&continued[..4], rows);
    assert_eq!(continued[4]["content"], "Continuing.");
    let desktop: Value = f
        .read(ID)
        .header(GRANT_HEADER, f.grant("owner", "anthropic").expose())
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(desktop.get("history").is_none());
    f.finish.notify_one();
    let _ = stream.bytes().await?;
    let committed = f.wait_for("ready").await?;
    assert_eq!(
        committed["history"]["messages"].as_array().unwrap().len(),
        2
    );
    assert_eq!(
        committed["history"]["messages"][1]["content"],
        "done on gateway"
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn scope_and_missing_receipt_never_promote_an_older_success() -> Result<()> {
    let f = Fixture::start().await?;
    f.desktop(FIRST, "hello").send().await?.error_for_status()?;
    assert_eq!(f.read(ID).send().await?.status(), 401);
    for (tenant, provider, id, status) in [
        ("other", "openai", ID, 404),
        ("owner", "worker", ID, 403),
        ("owner", "anthropic", "session_exec-no", 400),
        ("owner", "anthropic", "session_other", 404),
    ] {
        assert_eq!(
            f.read(id)
                .header(GRANT_HEADER, f.grant(tenant, provider).expose())
                .send()
                .await?
                .status(),
            status
        );
    }
    assert_eq!(f.desktop(SECOND, "lost").send().await?.status(), 409);
    let data = f.wait_for("blocked").await?;
    assert_eq!(data["reason"], "unknown_outcome");
    assert_eq!(data["failed_turn_id"], SECOND);
    // A replay of the desktop POST may arrive even though there is no
    // completed row for this ID. Never dispatch it a second time.
    assert_eq!(f.desktop(SECOND, "lost").send().await?.status(), 409);
    assert_eq!(f.phone(THIRD, FIRST).send().await?.status(), 409);
    assert_eq!(data["revision"], FIRST);
    assert!(data.get("history").is_none());
    assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    Ok(())
}

#[tokio::test]
async fn new_phone_input_is_not_a_retry_of_a_stopped_turn() -> Result<()> {
    for prompt in ["lost", "lost-inference", "fail"] {
        let f = Fixture::start().await?;
        f.desktop(FIRST, "hello").send().await?.error_for_status()?;
        assert!(
            !f.desktop(SECOND, prompt)
                .send()
                .await?
                .status()
                .is_success()
        );
        let stopped = f.wait_for("blocked").await?;
        assert_eq!(stopped["revision"], FIRST);
        assert_eq!(stopped["after_turn_id"], SECOND);
        assert_eq!(stopped["failed_turn_id"], SECOND);
        assert_eq!(
            f.fresh(SECOND, SECOND, Some(FIRST)).send().await?.status(),
            409
        );
        assert_eq!(
            f.fresh(THIRD, FIRST, Some(FIRST)).send().await?.status(),
            409
        );
        assert_eq!(f.fresh(THIRD, SECOND, None).send().await?.status(), 409);
        assert_eq!(f.calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            f.fresh(THIRD, SECOND, Some(FIRST)).send().await?.status(),
            202
        );
        let ready = f.wait_for("ready").await?;
        assert_eq!(ready["revision"], THIRD);
        assert!(ready.get("after_turn_id").is_none());
        assert_eq!(ready["history"]["messages"][2]["content"], "phone");
        assert_eq!(ready["history"]["messages"].as_array().unwrap().len(), 4);
        assert_eq!(f.desktop(SECOND, prompt).send().await?.status(), 409);
        assert_eq!(f.calls.load(Ordering::SeqCst), 3);
    }
    Ok(())
}

#[tokio::test]
async fn another_stopped_attempt_invalidates_a_fresh_send_with_the_same_parent() -> Result<()> {
    let f = Fixture::start().await?;
    assert_eq!(f.desktop(FIRST, "lost").send().await?.status(), 409);
    assert_eq!(f.wait_for("blocked").await?["after_turn_id"], FIRST);
    assert_eq!(f.desktop(SECOND, "lost").send().await?.status(), 409);
    assert_eq!(f.fresh(THIRD, FIRST, None).send().await?.status(), 409);
    assert_eq!(f.fresh(THIRD, SECOND, None).send().await?.status(), 202);
    assert_eq!(f.wait_for("ready").await?["revision"], THIRD);
    assert_eq!(f.calls.load(Ordering::SeqCst), 3);
    Ok(())
}

#[tokio::test]
async fn inference_disconnect_keeps_the_wire_uncertainty_on_reopen() -> Result<()> {
    let f = Fixture::start().await?;
    f.desktop(FIRST, "hello").send().await?.error_for_status()?;
    let response = f.desktop(SECOND, "lost-inference").send().await?;
    assert!(!response.status().is_success());
    assert!(
        response
            .text()
            .await?
            .contains("hosted turn outcome unknown:")
    );
    let data = f.wait_for("blocked").await?;
    assert_eq!(data["reason"], "unknown_outcome");
    assert_eq!(data["failed_turn_id"], SECOND);
    assert_eq!(data["revision"], FIRST);
    assert_eq!(
        f.desktop(SECOND, "lost-inference").send().await?.status(),
        409
    );
    assert_eq!(f.phone(THIRD, FIRST).send().await?.status(), 409);
    assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    Ok(())
}

#[test]
fn ordinary_errors_and_known_stops_do_not_require_unknown_outcome_acknowledgement() {
    for detail in [
        "provider unavailable",
        "hosted turn explicitly cancelled",
        "hosted turn not replayable: out of quota",
        "hosted inference retries exhausted",
        r#"arbitrary provider prose: {"message":"tool outcome unknown\u003a"}"#,
        r#"OpenAI API error 401 Unauthorized: {"error":{"arguments":{"message":"tool outcome unknown\u003a"}}}"#,
    ] {
        assert_eq!(Outcome::failure(&anyhow::anyhow!(detail)), Outcome::Failed);
    }
}

#[tokio::test]
async fn stop_during_cleanup_preserves_only_known_lost_receipts() -> Result<()> {
    use jcode_provider_core::recovery::HOSTED_UNKNOWN;
    for (prompt, reason) in [
        ("cleanup-known", "failed"),
        ("cleanup-tool", "unknown_outcome"),
        ("cleanup-inference", "unknown_outcome"),
    ] {
        let f = Fixture::start().await?;
        f.desktop(FIRST, "hello").send().await?.error_for_status()?;
        let turn = tokio::spawn(f.desktop(SECOND, prompt).send());
        tokio::time::timeout(Duration::from_secs(3), f.started.notified()).await?;
        let stop = f
            .client
            .post(f.url(&format!("/v1/sessions/{ID}/turns/{SECOND}/cancel")))
            .header(GRANT_HEADER, f.grant("owner", "anthropic").expose())
            .send()
            .await?;
        assert_eq!(stop.status(), 202);
        let response = turn.await??;
        assert_eq!(response.status(), 409);
        let body = response.text().await?;
        let data = f.wait_for("blocked").await?;
        assert_eq!(data["reason"], reason, "{prompt}: {body}");
        assert_eq!(data["revision"], FIRST);
        assert_eq!(data["failed_turn_id"], SECOND);
        assert_eq!(body.contains(HOSTED_UNKNOWN), reason == "unknown_outcome");
        assert_eq!(
            body.contains("turn explicitly cancelled"),
            reason == "failed"
        );
        assert!(!body.contains("private"));
        assert_eq!(f.desktop(SECOND, prompt).send().await?.status(), 409);
        assert_eq!(f.phone(THIRD, FIRST).send().await?.status(), 409);
        assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    }
    Ok(())
}

#[tokio::test]
async fn historical_loss_is_not_a_fresh_desktop_or_phone_submission() -> Result<()> {
    for phone in [false, true] {
        let f = Fixture::start().await?;
        assert_eq!(f.desktop(FIRST, "lost").send().await?.status(), 409);
        f.desktop(SECOND, "hello")
            .send()
            .await?
            .error_for_status()?;
        let replay = if phone {
            f.phone(FIRST, SECOND)
        } else {
            f.desktop(&FIRST.to_ascii_uppercase(), "duplicate")
                .header(STREAM_TURN_HEADER, "1")
        };
        assert_eq!(replay.send().await?.status(), 409, "phone={phone}");
        assert_eq!(f.calls.load(Ordering::SeqCst), 2);
        let view = f.wait_for("ready").await?;
        assert_eq!(view["revision"], SECOND);
        assert!(!view.to_string().contains(FIRST));
        // The failed ID is not a committed pair or a restriction on a fresh ID.
        assert_eq!(f.phone(THIRD, SECOND).send().await?.status(), 202);
        assert_eq!(f.wait_for("ready").await?["revision"], THIRD);
        assert_eq!(f.calls.load(Ordering::SeqCst), 3);
    }
    Ok(())
}

#[tokio::test]
async fn only_a_verified_handoff_can_continue_a_recent_uuid() -> Result<()> {
    let f = Fixture::start().await?;
    assert_eq!(f.desktop(FIRST, "lost").send().await?.status(), 409);
    // A draining gateway may have written only the old seal.
    let path = f
        ._root
        .path()
        .join(format!("tenants/owner/sessions/{ID}.checkpoint.json"));
    let mut cp: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    cp.as_object_mut().unwrap().remove("recent_attempt_ids");
    std::fs::write(&path, serde_json::to_vec(&cp)?)?;
    let post = || f.desktop(SECOND, "moving").header("x-jcode-handoff", "v1");
    let first = tokio::spawn(post().send());
    tokio::time::timeout(Duration::from_secs(3), f.started.notified()).await?;
    let original = f.wait_for("active").await?["active_turn_started_at_ms"]
        .as_u64()
        .unwrap();
    f.client
        .post(f.url("/v1/admin/drain"))
        .header(ADMIN_TOKEN_HEADER, "drain-test")
        .send()
        .await?
        .error_for_status()?;
    f.finish.notify_one();
    let body: Value = first.await??.error_for_status()?.json().await?;
    let resume = |proof: &str| -> Result<_> {
        let mut req = post().header("x-jcode-resume", proof).build()?;
        req.url_mut().set_path(&format!("/v1/sessions/{ID}/resume"));
        Ok(f.client.execute(req))
    };
    let proof = body["handoff"].as_str().unwrap();
    assert_eq!(post().send().await?.status(), 409);
    assert_eq!(resume("invalid")?.await?.status(), 409);
    let continuing = tokio::spawn(resume(proof)?);
    tokio::time::timeout(Duration::from_secs(3), f.started.notified()).await?;
    let resumed = f.wait_for("active").await?;
    assert_eq!(resumed["active_turn_id"], SECOND);
    assert_eq!(resumed["active_turn_started_at_ms"], original);
    let successor = ServerlessGateway::start(
        "127.0.0.1:0".parse()?,
        f._root.path().to_owned(),
        "unused".into(),
        f.signer.clone(),
    )
    .await?;
    let remote: Value = f
        .client
        .get(format!(
            "http://{}/v1/sessions/{ID}/continuity",
            successor.addr()
        ))
        .header(GRANT_HEADER, f.grant("owner", "anthropic").expose())
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(remote["state"], "active");
    assert_eq!(remote["active_turn_id"], SECOND);
    assert!(remote.get("active_turn_started_at_ms").is_none());
    let cp: TurnCheckpoint = serde_json::from_slice(&std::fs::read(&path)?)?;
    assert!(cp.in_flight && !cp.can_dispatch());
    assert!(cp.pending_dispatch.is_none() && cp.grant_provider.is_none());
    assert!(scan_inflight_checkpoints(f._root.path()).is_empty());
    let progress = f
        .client
        .get(f.url(&format!("/v1/sessions/{ID}/turns/{SECOND}/progress")))
        .header(GRANT_HEADER, f.grant("owner", "anthropic").expose())
        .header("x-jcode-continuity-view", "mobile")
        .send()
        .await?;
    assert_eq!(
        progress.status(),
        200,
        "an active resume must be visible to its owner"
    );
    let projected: Value = progress.json().await?;
    assert!(projected["seq"].is_u64() && projected.get("text").is_none());
    f.finish.notify_one();
    assert_eq!(continuing.await??.status(), 200);
    assert_eq!(resume(proof)?.await?.status(), 409);
    assert_eq!(f.desktop(FIRST, "duplicate").send().await?.status(), 409);
    let cp: Value = serde_json::from_slice(&std::fs::read(path)?)?;
    assert_eq!(cp["recent_attempt_ids"], json!([FIRST, SECOND]));
    assert_eq!(f.calls.load(Ordering::SeqCst), 3);
    Ok(())
}

#[test]
fn attempts_reject_before_eviction_and_preserve_interrupted_legacy_ids() -> Result<()> {
    let root = tempfile::tempdir()?;
    let ctx = TenantContext::remote(
        TenantId::remote("owner")?,
        root.path(),
        "unused",
        SecretString::new("grant"),
    )?;
    let mut cp = json!({"session_id":ID, "tenant_id":"owner", "unfinished":true,
        "provider":"worker", "prompt":"interrupted", "pending_turn_id":FIRST, "updated_at_unix_s":0});
    let store = |cp: &Value| {
        ctx.store().replace_scoped(
            format!("sessions/{ID}.checkpoint.json"),
            &serde_json::to_vec(cp).unwrap(),
        )
    };
    store(&cp)?;
    assert!(prepare_attempt(&ctx, ID, FIRST, false).is_err());
    assert_eq!(prepare_attempt(&ctx, ID, SECOND, false)?.1, [FIRST, SECOND]);
    let ids: Vec<_> = (0..MAX_ATTEMPTS)
        .map(|_| uuid::Uuid::new_v4().to_string())
        .collect();
    cp["pending_turn_id"] = json!(ids.last());
    cp["recent_attempt_ids"] = json!(ids);
    store(&cp)?;
    assert!(prepare_attempt(&ctx, ID, &ids[0], false).is_err());
    let next = prepare_attempt(&ctx, ID, THIRD, false)?.1;
    assert_eq!(&next[..MAX_ATTEMPTS - 1], &ids[1..]);
    assert_eq!(next[MAX_ATTEMPTS - 1], THIRD);
    Ok(())
}

#[tokio::test]
async fn historical_loss_survives_another_failure_and_a_new_gateway() -> Result<()> {
    let mut f = Fixture::start().await?;
    for turn in [FIRST, SECOND] {
        assert_eq!(f.desktop(turn, "lost").send().await?.status(), 409);
    }
    f.gateway = ServerlessGateway::start_with_handlers(
        "127.0.0.1:0".parse()?,
        f._root.path().into(),
        "unused".into(),
        f.signer.clone(),
        f.handlers.clone(),
    )
    .await?;
    assert_eq!(f.desktop(FIRST, "duplicate").send().await?.status(), 409);
    assert_eq!(f.wait_for("blocked").await?["failed_turn_id"], SECOND);
    assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    Ok(())
}

#[tokio::test]
async fn historical_loss_survives_a_legacy_turn_without_an_identity() -> Result<()> {
    let f = Fixture::start().await?;
    assert_eq!(f.desktop(FIRST, "lost").send().await?.status(), 409);
    let legacy = f
        .client
        .post(f.url(&format!("/v1/sessions/{ID}/turn")))
        .header(GRANT_HEADER, f.grant("owner", "anthropic").expose())
        .json(&json!({"provider":"anthropic", "prompt":"hello", "context":{}}));
    legacy.send().await?.error_for_status()?;
    assert_eq!(f.desktop(FIRST, "duplicate").send().await?.status(), 409);
    assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    Ok(())
}

#[tokio::test]
async fn historical_loss_does_not_authorize_stopping_an_unrelated_turn() -> Result<()> {
    let f = Fixture::start().await?;
    assert_eq!(f.desktop(FIRST, "lost").send().await?.status(), 409);
    let active = tokio::spawn(f.desktop(SECOND, "pause").send());
    tokio::time::timeout(Duration::from_secs(3), f.started.notified()).await?;
    let replacement = f
        .desktop(FIRST, "duplicate")
        .header(SUPERSEDE_STALE_TURN_HEADER, SECOND)
        .send()
        .await?;
    f.finish.notify_one();
    assert_eq!(active.await??.status(), 200);
    assert_eq!(replacement.status(), 409);
    assert_eq!(f.wait_for("ready").await?["revision"], SECOND);
    assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    Ok(())
}

#[tokio::test]
async fn stale_owner_duplicate_does_not_stop_the_original_executor() -> Result<()> {
    let f = Fixture::start().await?;
    f.desktop(FIRST, "hello").send().await?.error_for_status()?;
    let active = tokio::spawn(f.desktop(SECOND, "pause").send());
    tokio::time::timeout(Duration::from_secs(3), f.started.notified()).await?;
    let replacement = f
        .desktop(FIRST, "duplicate")
        .header(SUPERSEDE_STALE_TURN_HEADER, SECOND)
        .send()
        .await?;
    assert_eq!(replacement.status(), 409);
    f.finish.notify_one();
    assert_eq!(active.await??.status(), 200);
    assert_eq!(f.wait_for("ready").await?["revision"], SECOND);
    assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    Ok(())
}

#[tokio::test]
async fn stale_owner_can_replace_a_cleanly_stopped_native_turn() -> Result<()> {
    let f = Fixture::start().await?;
    let active = tokio::spawn(f.desktop(FIRST, "pause").send());
    tokio::time::timeout(Duration::from_secs(3), f.started.notified()).await?;
    let replacement = f
        .desktop(SECOND, "replacement")
        .header(SUPERSEDE_STALE_TURN_HEADER, FIRST)
        .send()
        .await?;
    assert_eq!(active.await??.status(), 409);
    assert_eq!(replacement.status(), 200);
    assert_eq!(f.wait_for("ready").await?["revision"], SECOND);
    assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    Ok(())
}

#[tokio::test]
async fn stale_owner_cannot_replace_a_turn_with_a_known_lost_receipt() -> Result<()> {
    let f = Fixture::start().await?;
    f.desktop(FIRST, "hello").send().await?.error_for_status()?;
    let active = tokio::spawn(f.desktop(SECOND, "cleanup-inference").send());
    tokio::time::timeout(Duration::from_secs(3), f.started.notified()).await?;
    for _ in 0..2 {
        let replacement = f
            .desktop(THIRD, "replacement")
            .header(SUPERSEDE_STALE_TURN_HEADER, SECOND)
            .send()
            .await?;
        assert_eq!(replacement.status(), 409);
        assert!(
            replacement
                .text()
                .await?
                .contains(jcode_provider_core::recovery::HOSTED_UNKNOWN)
        );
    }
    assert_eq!(active.await??.status(), 409);
    let view = f.wait_for("blocked").await?;
    assert_eq!(view["failed_turn_id"], SECOND);
    assert_eq!(view["reason"], "unknown_outcome");
    assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    Ok(())
}

#[tokio::test]
async fn explicit_phone_message_reuses_history_and_requires_desktop_reconciliation() -> Result<()> {
    let f = Fixture::start().await?;
    assert_eq!(f.phone(SECOND, FIRST).send().await?.status(), 409);
    f.desktop(FIRST, "hello").send().await?.error_for_status()?;
    assert_eq!(f.phone(SECOND, THIRD).send().await?.status(), 409);
    assert_eq!(f.phone(FIRST, FIRST).send().await?.status(), 409);
    let ack = f
        .phone(SECOND, FIRST)
        .json(
            &json!({"session_id":ID, "revision":FIRST, "content":"phone",
            "images":[["image/png", "AQID"], ["image/jpeg", "BAU="]]}),
        )
        .send()
        .await?;
    assert_eq!(ack.status(), 202);
    assert_eq!(
        ack.json::<Value>().await?,
        json!({"session_id":ID,"tenant_id":"owner","turn_id":SECOND})
    );
    let ready = f.wait_for("ready").await?;
    assert_eq!(ready["revision"], SECOND);
    assert_eq!(ready["history"]["messages"].as_array().unwrap().len(), 4);
    let images = &ready["history"]["images"];
    assert_eq!(images[0]["media_type"], "image/png");
    assert_eq!(images[0]["data"], "AQID");
    assert_eq!(images[1]["data"], "BAU=");
    assert_eq!(images[1]["anchor"]["ordinal"], 1);
    assert_eq!(f.phone(THIRD, FIRST).send().await?.status(), 409);
    let desktop: Value = f
        .read(ID)
        .header(GRANT_HEADER, f.grant("owner", "anthropic").expose())
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(
        desktop["committed"][1],
        json!({"turn_id":SECOND,"mobile":true,"prompt":"phone","response":"done on gateway"})
    );
    for rev in [None, Some(FIRST), Some(SECOND)] {
        let mut req = f.desktop(THIRD, "stale").header(STREAM_TURN_HEADER, "1");
        if let Some(rev) = rev {
            req = req.header("X-Jcode-Continuity-Revision", rev);
        }
        let rejection = req.send().await?;
        assert_eq!(rejection.status(), 409);
        assert_eq!(
            rejection.text().await?,
            "session revision changed; reopen to sync the original chat"
        );
    }
    assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    let history = [
        ("user", "phone"),
        ("assistant", "done on gateway"),
        ("user", "local addition"),
    ]
    .map(|(role, text)| json!({"role":role,"content":[{"type":"text","text":text}]}));
    f.desktop(THIRD, "return")
        .header("X-Jcode-Continuity-Revision", SECOND)
        .json(&json!({"provider":"anthropic","prompt":"return","context":{"history":history}}))
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(f.wait_for("ready").await?["revision"], THIRD);
    assert_eq!(f.calls.load(Ordering::SeqCst), 3);
    // The next native submission can only prove the history the computer
    // actually saw. Its baseline must not include invisible gateway rounds.
    let saved: Value = f
        .client
        .get(f.url(&format!("/v1/sessions/{ID}")))
        .header(GRANT_HEADER, f.grant("owner", "anthropic").expose())
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(
        &saved["relay_history"].as_array().unwrap()[..3],
        history.as_slice()
    );
    assert_eq!(saved["relay_history"].as_array().unwrap().len(), 5);
    assert_eq!(saved["context"]["history"].as_array().unwrap().len(), 7);
    // The desktop only supplied a caption. The authoritative history must
    // still include both original media blocks after the next desktop turn.
    let blocks = saved["context"]["history"][2]["content"]
        .as_array()
        .unwrap();
    assert_eq!(
        blocks
            .iter()
            .filter_map(|b| b["data"].as_str())
            .collect::<Vec<_>>(),
        ["AQID", "BAU="]
    );
    Ok(())
}

#[tokio::test]
async fn phone_media_is_all_or_nothing_and_needs_no_typed_caption() -> Result<()> {
    let f = Fixture::start().await?;
    f.desktop(FIRST, "hello").send().await?.error_for_status()?;
    let post = |content: &str, images: Value| {
        f.phone(SECOND, FIRST).json(&json!({
            "session_id":ID, "revision":FIRST, "content":content, "images":images
        }))
    };
    for images in [
        json!([["image/png", "AQID"], ["image/jpeg", "!"]]),
        json!([["text/html", "AQID"]]),
        json!([["video/mp4", "AQID"]]),
        json!(vec![["image/png", "AQID"]; 5]),
    ] {
        assert_eq!(
            post("do not send alone", images).send().await?.status(),
            400
        );
    }
    assert_eq!(post(" ", json!([])).send().await?.status(), 400);
    assert_eq!(f.calls.load(Ordering::SeqCst), 1);
    let photo = json!([["image/png", "AQID"]]);
    assert_eq!(post("", photo.clone()).send().await?.status(), 202);
    let ready = f.wait_for("ready").await?;
    assert_eq!(ready["revision"], SECOND);
    assert_eq!(
        ready["history"]["messages"][2]["content"],
        "Media attached."
    );
    assert_eq!(ready["history"]["images"][0]["data"], "AQID");
    assert_eq!(post("", photo).send().await?.status(), 409);
    assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    Ok(())
}

#[tokio::test]
async fn rejects_mixed_owners_wrong_provider_and_excess_phone_authority() -> Result<()> {
    let f = Fixture::start().await?;
    f.desktop(FIRST, "hello").send().await?.error_for_status()?;
    let base = json!({"session_id":ID,"content":"phone","revision":FIRST});
    let post = |provider: &str| {
        f.client
            .post(f.url(POST))
            .header(GRANT_HEADER, f.grant("owner", provider).expose())
            .header(TURN_ID_HEADER, SECOND)
    };
    assert_eq!(
        post("anthropic")
            .bearer_auth("owner")
            .json(&base)
            .send()
            .await?
            .status(),
        400
    );
    for (provider, bearer, status) in [
        ("anthropic", None, 401),
        ("openai", Some("owner"), 409),
        ("anthropic", Some("other"), 403),
        ("worker", Some("owner"), 403),
    ] {
        let mut req = post(provider).header(CAPABILITIES_HEADER, CAP_NATIVE_CONTINUITY_V1);
        if let Some(token) = bearer {
            req = req.bearer_auth(token);
        }
        assert_eq!(req.json(&base).send().await?.status(), status);
    }
    for field in [
        "worker",
        "system",
        "history",
        "context",
        "tool_scope",
        "images",
        "provider",
    ] {
        let mut body = base.clone();
        body[field] = json!({});
        assert_eq!(
            f.phone(SECOND, FIRST).json(&body).send().await?.status(),
            400
        );
    }
    assert_eq!(f.calls.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn overlapping_gateways_admit_only_one_mobile_followup_per_revision() -> Result<()> {
    let f = Fixture::start().await?;
    f.desktop(FIRST, "hello").send().await?.error_for_status()?;
    let other = ServerlessGateway::start_with_handlers(
        "127.0.0.1:0".parse()?,
        f._root.path().into(),
        "unused".into(),
        f.signer.clone(),
        f.handlers.clone(),
    )
    .await?;
    let mut request = f.phone(THIRD, FIRST).build()?;
    request
        .url_mut()
        .set_port(Some(other.addr().port()))
        .unwrap();
    let (one, two) = tokio::join!(f.phone(SECOND, FIRST).send(), f.client.execute(request));
    let mut codes = [one?.status().as_u16(), two?.status().as_u16()];
    codes.sort();
    assert_eq!(codes, [202, 409]);
    let result = f.wait_for("ready").await?;
    assert!(matches!(result["revision"].as_str(), Some(SECOND | THIRD)));
    assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    Ok(())
}
