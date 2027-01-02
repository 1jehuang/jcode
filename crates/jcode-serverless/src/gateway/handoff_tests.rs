use super::*;
use serde_json::json;
use tokio::sync::Notify;

struct Fixture {
    root: Arc<tempfile::TempDir>,
    gateway: ServerlessGateway,
    client: reqwest::Client,
    grant: SecretString,
    store: crate::TenantStore,
    finish_round: Arc<Notify>,
    prefix_ready: Arc<Notify>,
    issued: Arc<StdMutex<Vec<(String, u64)>>>,
}

const SNAPSHOT: &str = "handoffs/session.json";
const TRANSCRIPT: &str = "sessions/session.json";

fn measured_usage(prompt: &str, resumed: bool) -> TurnUsage {
    let response_usage = match prompt {
        "missing final counters" if resumed => None,
        "empty" => Some(ResponseUsage {
            input_includes_cache: Some(false),
            ..Default::default()
        }),
        _ => Some(ResponseUsage {
            input_tokens: Some(if resumed { 7 } else { 31 }),
            output_tokens: Some(0),
            cache_read_input_tokens: Some(3),
            input_includes_cache: Some(true),
            ..Default::default()
        }),
    };
    TurnUsage {
        response_usage,
        model: if prompt == "invalid model" {
            "bad\nmodel"
        } else {
            "native"
        }
        .into(),
        tokens: Some(100),
        input_tokens: Some(80),
        output_tokens: Some(20),
        api_cost_usd: Some(0.25),
        execution_env: Some("private".into()),
        execution_env_local: Some(false),
    }
}

impl Fixture {
    async fn new(ttl: u64) -> Self {
        Self::on_volume(ttl, Arc::new(tempfile::tempdir().unwrap())).await
    }

    async fn on_volume(ttl: u64, root: Arc<tempfile::TempDir>) -> Self {
        let tenant = TenantId::remote("rolling").unwrap();
        let signer = TenantGrantSigner::new(SecretString::new("test-key"));
        let grant = signer.issue(&tenant, "openai", ttl);
        let store = crate::TenantStore::for_tenant(root.path(), tenant).unwrap();
        let finish_round = Arc::new(Notify::new());
        let gate = finish_round.clone();
        let prefix_ready = Arc::new(Notify::new());
        let ready = prefix_ready.clone();
        let issued = Arc::new(StdMutex::new(Vec::new()));
        let observed = issued.clone();
        let verifier = signer.clone();
        let executor: TurnExecutor = Arc::new(move |ctx, _, request| {
            let crate::CredentialTransport::AuthProxy { grant, .. } = ctx.transport() else {
                panic!("missing proxy grant")
            };
            let (_, slot, expiry) = verifier
                .verify_with_expiry(grant.current().unwrap().expose())
                .unwrap();
            observed.lock().unwrap().push((slot, expiry));
            let gate = gate.clone();
            let ready = ready.clone();
            Box::pin(async move {
                let context = request.context.unwrap();
                let resume = take_resume();
                let usage = measured_usage(&request.prompt, resume.is_some());
                let cost = live_api_cost_reporter().unwrap();
                if request.prompt == "metered" {
                    cost(jcode_provider_core::SessionApiCost {
                        nanos: 7,
                        partial: true,
                    });
                }
                if request.prompt == "large prefix" {
                    cancellation::current_progress().unwrap().update(|p| {
                        p.text = "πtail".to_owned();
                        p.events = vec![
                            LiveTurnEvent::ToolInput {
                                id: None,
                                delta: "x".repeat(256 * 1024),
                            },
                            LiveTurnEvent::Text {
                                text: "tail".into(),
                            },
                        ];
                        p.seq += 1;
                    });
                    ready.notify_one();
                }
                let resumed = resume.is_some();
                if !resumed || request.prompt == "handoff chain" {
                    tokio::time::timeout(Duration::from_secs(5), gate.notified())
                        .await
                        .unwrap();
                    if request.prompt == "uncertain" {
                        uncertain();
                    }
                    if request.prompt == "guarded workspace" {
                        assert!(can_reverify_workspace());
                        assert!(yield_with_claims(
                            json!({"completed": 1}),
                            &HashSet::from(["claimed-tool".into()])
                        ));
                    } else {
                        assert_eq!(requested(), yield_state(json!({"completed": 1})));
                    }
                }
                let response = if let Some(state) = resume {
                    if request.prompt == "guarded workspace" {
                        assert!(
                            ctx.sandbox_workspace("session")
                                .is_some_and(MobileWorkspace::is_live)
                        );
                        assert_eq!(take_claims(), HashSet::from(["claimed-tool".into()]));
                        assert!(take_claims().is_empty());
                    }
                    assert_eq!(state, json!({"completed": 1}));
                    if request.prompt == "missing after handoff" {
                        assert!(LiveVaultSync::capture().request());
                        return Err(VaultRouteError::Missing.into());
                    }
                    format!(
                        "resumed:{}:{}",
                        context.feedback_enabled, context.retry_recoverable_rate_limits
                    )
                } else {
                    "finished here".into()
                };
                if request.prompt == "metered" {
                    cost(jcode_provider_core::SessionApiCost {
                        nanos: if resumed { 23 } else { 19 },
                        partial: false,
                    });
                }
                Ok(TurnResult {
                    response,
                    usage: Some(usage),
                    served_account: None,
                    context: None,
                })
            })
        });
        let gateway = ServerlessGateway::start_with_handlers(
            "127.0.0.1:0".parse().unwrap(),
            root.path().into(),
            "http://unused".into(),
            signer,
            GatewayHandlers {
                account_verifier: Some(Arc::new(|key| {
                    Box::pin(async move {
                        TenantId::remote(if key == "test-account-only" {
                            "rolling"
                        } else {
                            "foreign"
                        })
                    })
                })),
                mobile_models: Some(|_| vec![]),
                turn_executor: Some(executor),
                admin_token: Some(SecretString::new("drain-test")),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        Self {
            root,
            gateway,
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            grant,
            store,
            finish_round,
            prefix_ready,
            issued,
        }
    }

    fn post(&self, token: Option<&str>, body: &Value) -> reqwest::RequestBuilder {
        self.post_turn("same-turn", token, body)
    }

    fn post_turn(&self, turn: &str, token: Option<&str>, body: &Value) -> reqwest::RequestBuilder {
        let path = match (token.is_some(), !body["context"]["tool_scope"].is_null()) {
            (false, false) => "turn",
            (true, false) => "resume",
            (false, true) => "scoped-turn",
            (true, true) => "scoped-resume",
        };
        let post = self
            .client
            .post(format!(
                "http://{}/v1/sessions/session/{path}",
                self.gateway.addr()
            ))
            .header(GRANT_HEADER, self.grant.expose())
            .header("x-jcode-handoff", "v1")
            .json(body);
        let post = if turn.is_empty() {
            post
        } else {
            post.header(TURN_ID_HEADER, turn)
        };
        match token {
            Some(token) => post.header("x-jcode-resume", token),
            None => post,
        }
    }

    async fn drain(&self) {
        self.client
            .post(format!("http://{}/v1/admin/drain", self.gateway.addr()))
            .header(ADMIN_TOKEN_HEADER, "drain-test")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
    }

    // The SSE headers acknowledge admission. Hold the executor at its tool
    // boundary until the switch or the result lookup has actually happened.
    async fn start_round(&self, request: &Value) -> reqwest::Response {
        self.post(None, request)
            .header(STREAM_TURN_HEADER, "1")
            .header(RESPONSE_USAGE_HEADER, "1")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
    }

    fn read(&self, turn: &str, endpoint: &str) -> reqwest::RequestBuilder {
        self.client
            .get(format!(
                "http://{}/v1/sessions/session/turns/{turn}/{endpoint}",
                self.gateway.addr()
            ))
            .header(GRANT_HEADER, self.grant.expose())
    }

    async fn lookup(&self, turn: &str, endpoint: &str) -> reqwest::Response {
        self.read(turn, endpoint).send().await.unwrap()
    }

    async fn drain_during_round(&self, request: &Value) -> Value {
        let stream = self.start_round(request).await;
        self.drain().await;
        assert_eq!(self.lookup("other-turn", "result").await.status(), 404);
        assert_eq!(self.lookup("same-turn", "progress").await.status(), 200);
        self.finish_round.notify_one();
        terminal_body(stream).await
    }
}

async fn terminal_body(stream: reqwest::Response) -> Value {
    let wire = stream.text().await.unwrap();
    let mut data = wire.lines().filter_map(|l| l.strip_prefix("data: "));
    let event: Value = serde_json::from_str(data.next_back().unwrap()).unwrap();
    assert!(data.all(|line| !line.contains("response_usage")));
    assert_eq!(event["type"], "end");
    serde_json::from_str(event["body"].as_str().unwrap()).unwrap()
}

async fn response_json(request: reqwest::RequestBuilder) -> Value {
    request
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn reconnect_across_generations_preserves_the_delivery_channel() {
    for replacing_stream in [false, true] {
        let owner = Fixture::new(600).await;
        let next = Fixture::on_volume(600, owner.root.clone()).await;
        let elsewhere = Fixture::new(600).await;
        let turn = uuid::Uuid::new_v4().to_string();
        let stream = owner
            .post_turn(&turn, None, &native_request())
            .header(STREAM_TURN_HEADER, "1")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        owner.drain().await;
        assert_eq!(elsewhere.lookup(&turn, "progress").await.status(), 404);
        let other = uuid::Uuid::new_v4().to_string();
        assert_eq!(next.lookup(&other, "progress").await.status(), 404);
        assert_eq!(next.lookup(&other, "result").await.status(), 404);
        assert_eq!(next.lookup(&turn, "progress").await.status(), 200);
        let proof = response_json(
            next.read(&turn, "progress")
                .header(PROGRESS_FROM_HEADER, "probe"),
        )
        .await;
        assert!(proof["seq"].is_u64());
        assert!(
            proof.get("committed").is_none(),
            "an idle proof must not invent work"
        );
        if replacing_stream {
            assert_eq!(next.lookup(&turn, "result").await.status(), 202);
        }
        owner.finish_round.notify_one();
        let done = terminal_body(stream).await;
        assert_eq!(done["handoff"].is_string(), !replacing_stream);
        if replacing_stream {
            assert_eq!(done["response"], "finished here");
            assert_eq!(next.lookup(&turn, "result").await.status(), 200);
        }
        assert_eq!(next.lookup(&turn, "progress").await.status(), 404);
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn stop_after_cutover_reaches_only_the_original_active_turn() -> Result<()> {
    let owner = Fixture::new(600).await;
    let next = Fixture::on_volume(600, owner.root.clone()).await;
    let elsewhere = Fixture::new(600).await;
    let turn = uuid::Uuid::new_v4().to_string();
    let stream = owner
        .post_turn(&turn, None, &native_request())
        .header(STREAM_TURN_HEADER, "1")
        .send()
        .await?
        .error_for_status()?;
    owner.drain().await;
    let stop = |f: &Fixture, id: &str| {
        f.client
            .post(format!(
                "http://{}/v1/sessions/session/turns/{id}/cancel",
                f.gateway.addr()
            ))
            .header(GRANT_HEADER, f.grant.expose())
    };
    assert_eq!(stop(&elsewhere, &turn).send().await?.status(), 202);
    assert_eq!(
        stop(&next, &uuid::Uuid::new_v4().to_string())
            .send()
            .await?
            .status(),
        202
    );
    assert_eq!(
        stop(&next, &turn)
            .header("x-jcode-continuity-view", "mobile")
            .send()
            .await?
            .status(),
        404
    );
    assert_eq!(next.lookup(&turn, "progress").await.status(), 200);
    assert_eq!(stop(&next, &turn).send().await?.status(), 202);
    let terminal = tokio::time::timeout(Duration::from_secs(2), stream.text())
        .await
        .expect("Stop acknowledged without signalling the live owner")?;
    assert!(terminal.contains("turn explicitly cancelled"), "{terminal}");
    assert_eq!(next.lookup(&turn, "progress").await.status(), 404);
    assert_eq!(owner.issued.lock().unwrap().len(), 1);
    assert!(next.issued.lock().unwrap().is_empty());
    Ok(())
}

#[tokio::test]
async fn recovery_reads_skip_the_already_delivered_prefix() {
    for forwarded in [false, true] {
        if forwarded && !cfg!(target_os = "linux") {
            continue;
        }
        let owner = Fixture::new(600).await;
        let next = Fixture::on_volume(600, owner.root.clone()).await;
        let relay = if forwarded { &next } else { &owner };
        let turn = uuid::Uuid::new_v4().to_string();
        let mut request = native_request();
        request["prompt"] = json!("large prefix");
        let stream = owner
            .post_turn(&turn, None, &request)
            .header(STREAM_TURN_HEADER, "1")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        owner.prefix_ready.notified().await;
        owner.drain().await;
        let full: LiveTurnProgress = relay.lookup(&turn, "progress").await.json().await.unwrap();
        assert_eq!(full.events.len(), 2);
        let read = |endpoint, from| {
            relay
                .read(&turn, endpoint)
                .header("x-jcode-progress-from", from)
                .send()
        };
        let proof = read("progress", "probe")
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert!(proof.len() < 80, "unbounded proof: {} bytes", proof.len());
        assert_eq!(
            serde_json::from_slice::<Value>(&proof).unwrap(),
            json!({"seq":full.seq,"committed":true})
        );
        // Invalid UTF-8 boundary, overrun and an ambiguous cursor all fall back
        // to an ordinary complete snapshot without echoing a delta header.
        for r in [
            read("result", "1:1").await.unwrap(),
            read("result", "3:2").await.unwrap(),
            read("result", "+1:2").await.unwrap(),
            relay
                .read(&turn, "result")
                .header("x-jcode-progress-from", "1:2")
                .header("x-jcode-progress-from", "1:2")
                .send()
                .await
                .unwrap(),
        ] {
            assert_eq!(r.status(), 202);
            assert!(!r.headers().contains_key("x-jcode-progress-from"));
            assert_eq!(r.json::<LiveTurnProgress>().await.unwrap(), full);
        }
        let delta = read("result", "1:2").await.unwrap();
        assert_eq!(delta.status(), 202);
        assert_eq!(delta.headers()["x-jcode-progress-from"], "1:2");
        let suffix = delta.json::<LiveTurnProgress>().await.unwrap();
        assert_eq!(suffix.text, "tail");
        assert_eq!(suffix.events, full.events[1..]);
        assert_eq!(suffix.seq, full.seq);
        owner.finish_round.notify_one();
        assert_eq!(terminal_body(stream).await["response"], "finished here");
        let terminal = read("result", "1:2").await.unwrap();
        assert_eq!(terminal.status(), 200);
        assert!(!terminal.headers().contains_key("x-jcode-progress-from"));
        assert_eq!(read("progress", "probe").await.unwrap().status(), 404);
    }
}

fn native_request() -> Value {
    json!({"prompt":"continue", "provider":"openai", "context":{
        "feedback_enabled":true, "retry_recoverable_rate_limits":true,
        "submitting_client_env":"laptop", "route":{"model":"original"},
        "history":[{"role":"user","content":[{"type":"text","text":"prior"}]}]
    }})
}

#[tokio::test]
async fn session_cost_only_progress_and_strict_receipt_are_full_snapshots() {
    let f = Fixture::new(600).await;
    let request = json!({"provider":"openai", "prompt":"metered", "context":{},
        "session_api_cost":{"nanos":"99999","partial":false}});
    let mut stream = f.start_round(&request).await;
    let mut wire = Vec::new();
    // Hold the executor open. A progress frame flushed only at turn end fails.
    tokio::time::timeout(Duration::from_secs(3), async {
        while !wire.ends_with(b"\n\n") {
            wire.extend_from_slice(&stream.chunk().await.unwrap().unwrap());
        }
    })
    .await
    .unwrap();
    let frame: Value = serde_json::from_slice(wire.strip_prefix(b"data: ").unwrap()).unwrap();
    let first = json!({"nanos":"7", "partial":true});
    assert_eq!(frame["type"], "progress");
    assert_eq!(frame["session_api_cost"], first);
    assert!(frame["seq"].as_u64().unwrap() > 0);
    let poll = f.lookup("same-turn", "result").await;
    assert_eq!(poll.status(), 202);
    let pending = poll.json::<LiveTurnProgress>().await.unwrap();
    assert!(!pending.observed_work());
    assert_eq!(serde_json::json!(pending.session_api_cost), first);

    f.finish_round.notify_one();
    let expected = json!({"nanos":"19", "partial":false});
    assert_eq!(terminal_body(stream).await["session_api_cost"], expected);
    let read = || f.read("same-turn", "result");
    for old in [
        read(),
        read().header(SESSION_API_COST_HEADER, "true"),
        read()
            .header(SESSION_API_COST_HEADER, "1")
            .header(SESSION_API_COST_HEADER, "1"),
    ] {
        assert!(response_json(old).await.get("session_api_cost").is_none());
    }
    assert_eq!(
        response_json(read().header(SESSION_API_COST_HEADER, "1")).await["session_api_cost"],
        expected
    );
    assert_eq!(f.lookup("wrong-turn", "result").await.status(), 404);
    f.finish_round.notify_one();
    let another = response_json(f.post_turn("next", None, &request)).await;
    assert_eq!(
        another["session_api_cost"],
        json!({"nanos":"38", "partial":false})
    );
    assert_eq!(f.lookup("same-turn", "result").await.status(), 404);
}

#[tokio::test]
async fn session_cost_survives_handoff_once_without_equivalent_usage_or_resend() {
    let f = Fixture::new(600).await;
    let request = json!({"provider":"openai","prompt":"metered","context":{}});
    let first = f.drain_during_round(&request).await;
    let token = first["handoff"].as_str().unwrap();
    assert_eq!(first, json!({"handoff":token}));
    let post = response_json(f.post(Some(token), &request)).await;
    let get = response_json(
        f.read("same-turn", "result")
            .header(SESSION_API_COST_HEADER, "1"),
    )
    .await;
    assert_eq!(
        post["session_api_cost"],
        json!({"nanos":"42", "partial":false})
    );
    assert_eq!(get["session_api_cost"], post["session_api_cost"]);
    assert_eq!(
        f.post(Some(token), &request).send().await.unwrap().status(),
        409
    );
    let rows = session_usage::UsageRecords::load(f.root.path()).snapshot(true);
    assert_eq!(rows[0].api_cost_usd, Some(0.5));
}

#[tokio::test]
async fn response_usage_opt_in_is_per_request_and_independent_of_serving_model() {
    let f = Fixture::new(600).await;
    let mut request = native_request();
    request["response_usage"] = json!({"input_tokens": 999});
    f.finish_round.notify_one();
    let post = response_json(f.post(None, &request)).await;
    assert_eq!(
        post,
        json!({
            "session_id":"session", "tenant_id":"rolling", "turn_count":1,
            "response":"finished here", "served_account":null, "served_model":"native"
        })
    );
    let usage = json!({"input_tokens":31, "output_tokens":0,
        "cache_read_input_tokens":3, "input_includes_cache":true});
    let saved = f.store.read_scoped(TRANSCRIPT).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&saved).unwrap()["last_response_usage"],
        usage
    );
    let result = || f.read("same-turn", "result");
    let legacy = json!({"session_id":"session", "turn_id":"same-turn",
        "served_account":null, "response":"finished here"});
    assert_eq!(response_json(result()).await, legacy);
    assert_eq!(
        response_json(result().header(RESPONSE_USAGE_HEADER, "true")).await,
        legacy
    );
    let mut expected = legacy.clone();
    expected["served_model"] = json!("native");
    assert_eq!(
        response_json(result().header(SERVING_MODEL_HEADER, "1")).await,
        expected
    );
    let mut usage_only = legacy;
    usage_only["response_usage"] = usage.clone();
    assert_eq!(
        response_json(result().header(RESPONSE_USAGE_HEADER, "1")).await,
        usage_only
    );
    expected["response_usage"] = usage;
    assert_eq!(
        response_json(
            result()
                .header(SERVING_MODEL_HEADER, "1")
                .header(RESPONSE_USAGE_HEADER, "1")
        )
        .await,
        expected
    );

    let url = format!("http://{}/v1/sessions/session", f.gateway.addr());
    let export = response_json(
        f.client
            .get(&url)
            .header(GRANT_HEADER, f.grant.expose())
            .header(RESPONSE_USAGE_HEADER, "1"),
    )
    .await;
    assert!(export.get("last_response_usage").is_none());
    assert_eq!(export["turns"][0]["response"], "finished here");
    let admin = admin_transcript_view(
        ("rolling", "session"),
        Some(saved.clone()),
        None,
        None,
        None,
    )
    .unwrap();
    assert!(
        serde_json::from_slice::<Value>(&admin)
            .unwrap()
            .get("last_response_usage")
            .is_none()
    );
    let forge = f
        .client
        .put(&url)
        .header(GRANT_HEADER, f.grant.expose())
        .body(saved.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(forge.status(), 400);
    assert_eq!(f.store.read_scoped(TRANSCRIPT).unwrap(), saved);
}

#[tokio::test]
async fn only_identified_native_replies_with_real_counters_retain_response_usage() {
    let f = Fixture::new(600).await;
    for (id, provider, prompt, measured) in [
        ("first", "anthropic", "valid", true),
        ("next", "openai", "empty", false),
        ("bad", "openai", "invalid model", false),
        ("worker", "worker", "valid", false),
        ("", "openai", "valid", false),
    ] {
        let mut request = native_request();
        request["provider"] = json!(provider);
        request["prompt"] = json!(prompt);
        f.finish_round.notify_one();
        let body = response_json(
            f.post_turn(id, None, &request)
                .header(RESPONSE_USAGE_HEADER, "1"),
        )
        .await;
        let saved: Value =
            serde_json::from_slice(&f.store.read_scoped(TRANSCRIPT).unwrap()).unwrap();
        assert_eq!(body.get("response_usage").is_some(), measured, "{id}");
        assert_eq!(body.get("response_usage"), saved.get("last_response_usage"));
        assert!(body.get("usage").is_none());
        if id != "first" {
            assert_eq!(f.lookup("first", "result").await.status(), 404);
        }
    }
}

#[tokio::test]
async fn handoff_merges_totals_but_never_replays_earlier_response_usage() {
    for measured in [true, false] {
        let f = Fixture::new(600).await;
        let mut request = native_request();
        if !measured {
            request["prompt"] = json!("missing final counters");
        }
        let first = f.drain_during_round(&request).await;
        let token = first["handoff"].as_str().unwrap();
        assert_eq!(first, json!({"handoff": token}));
        let snapshot: Value =
            serde_json::from_slice(&f.store.read_scoped(SNAPSHOT).unwrap()).unwrap();
        assert_eq!(snapshot["usage"]["tokens"], 100);
        assert!(snapshot["usage"].get("response_usage").is_none());
        let last = response_json(
            f.post(Some(token), &request)
                .header(RESPONSE_USAGE_HEADER, "1"),
        )
        .await;
        let recovered = response_json(
            f.read("same-turn", "result")
                .header(RESPONSE_USAGE_HEADER, "1"),
        )
        .await;
        let expected = measured.then(|| {
            json!({"input_tokens":7, "output_tokens":0,
            "cache_read_input_tokens":3, "input_includes_cache":true})
        });
        assert_eq!(last.get("response_usage"), expected.as_ref());
        assert_eq!(recovered.get("response_usage"), expected.as_ref());
        let rows = session_usage::UsageRecords::load(f.root.path()).snapshot(true);
        assert_eq!(
            (rows[0].tokens, rows[0].input_tokens, rows[0].output_tokens),
            (Some(200), Some(160), Some(40))
        );
        assert_eq!(rows[0].api_cost_usd, Some(0.5));
    }
}

#[tokio::test]
async fn rolling_receiver_keeps_submission_metadata_and_both_legs_only_once() {
    let sender = Fixture::new(600).await;
    // The replacement starts before cutover, so its initial inventory is empty.
    let receiver = Fixture::on_volume(600, sender.root.clone()).await;
    let mut body = native_request();
    body["plan_title"] = json!("original plan");
    body["context"]["tool_scope"] = json!({"only":["read"]});
    let stream = sender
        .post(None, &body)
        .header(STREAM_TURN_HEADER, "1")
        .header("x-jcode-client-version", "1.2.3")
        .header("x-jcode-client-os", "linux")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    sender.drain().await;
    sender.finish_round.notify_one();
    let receipt = terminal_body(stream).await;
    let token = receipt["handoff"].as_str().unwrap();
    let resume = || {
        receiver
            .post(Some(token), &body)
            .header("x-jcode-client-version", "4.5.6")
    };
    response_json(resume()).await;
    let load = || {
        session_usage::UsageRecords::load(sender.root.path())
            .snapshot(true)
            .remove(0)
    };
    let row = load();
    assert_eq!(row.prompt_count, Some(1));
    assert_eq!(row.last_prompt.as_deref(), Some("continue"));
    assert_eq!(row.plan_title.as_deref(), Some("original plan"));
    assert_eq!(row.client_version.as_deref(), Some("1.2.3"));
    assert_eq!(row.client_os.as_deref(), Some("linux"));
    assert_eq!((row.tokens, row.api_cost_usd), (Some(200), Some(0.5)));
    assert_eq!(resume().send().await.unwrap().status(), 409);
    // An existing connection can still reach the first process, whose local
    // cache only saw the submission, never the completion or the refusal.
    sender.finish_round.notify_one();
    response_json(sender.post_turn("next", None, &body)).await;
    let row = load();
    assert_eq!(row.prompt_count, Some(2));
    assert_eq!((row.tokens, row.api_cost_usd), (Some(300), Some(0.75)));
    assert!(row.last_error.unwrap().message.starts_with("409:"));
}

#[tokio::test]
async fn rolling_rejection_does_not_restore_a_stale_usage_snapshot() {
    let first = Fixture::new(600).await;
    let body = native_request();
    first.finish_round.notify_one();
    response_json(first.post_turn("first", None, &body)).await;
    let next = Fixture::on_volume(600, first.root.clone()).await;
    let pending = next.start_round(&body).await;
    let reject = || {
        first
            .post(None, &body)
            .header(CAPABILITIES_HEADER, "other")
            .send()
    };
    let load = || {
        session_usage::UsageRecords::load(first.root.path())
            .snapshot(true)
            .remove(0)
    };
    assert_eq!(reject().await.unwrap().status(), 426);
    assert_eq!(load().prompt_count, Some(2));
    next.finish_round.notify_one();
    terminal_body(pending).await;
    assert_eq!(reject().await.unwrap().status(), 426);
    let row = load();
    assert_eq!(row.prompt_count, Some(2));
    assert_eq!((row.tokens, row.api_cost_usd), (Some(200), Some(0.5)));
    assert!(row.last_error.unwrap().message.starts_with("426:"));
}

#[tokio::test]
async fn another_window_cannot_supersede_a_live_turn_by_default() {
    let f = Fixture::new(600).await;
    let body = native_request();
    let id = uuid::Uuid::new_v4().to_string();
    let first = f
        .post_turn(&id, None, &body)
        .header(STREAM_TURN_HEADER, "1")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    for stale in [
        None,
        Some("1"),
        Some(uuid::Uuid::new_v4().to_string().as_str()),
    ] {
        let mut post = f.post_turn("other-window", None, &body);
        if let Some(stale) = stale {
            post = post.header(SUPERSEDE_STALE_TURN_HEADER, stale);
        }
        let response = post.header(STREAM_TURN_HEADER, "1").send().await.unwrap();
        assert_eq!(response.status(), 409);
        assert_eq!(
            response.text().await.unwrap(),
            "session already has an active turn"
        );
    }
    f.finish_round.notify_one();
    let wire = first.text().await.unwrap();
    assert!(wire.contains("finished here"), "{wire}");
    assert!(!wire.contains("cancelled"));
}

#[tokio::test]
async fn a_restarted_owner_can_supersede_only_its_recorded_turn() {
    let f = Fixture::new(600).await;
    let body = native_request();
    let id = uuid::Uuid::new_v4().to_string();
    let first = f
        .post_turn(&id, None, &body)
        .header(STREAM_TURN_HEADER, "1")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let replacement = f
        .post_turn("restarted", None, &body)
        .header(STREAM_TURN_HEADER, "1")
        .header(SUPERSEDE_STALE_TURN_HEADER, &id)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(
        first
            .text()
            .await
            .unwrap()
            .contains("turn explicitly cancelled")
    );
    f.finish_round.notify_one();
    assert!(replacement.text().await.unwrap().contains("finished here"));
}

#[tokio::test]
async fn handoff_chain_binds_verified_slot_and_never_upgrades_legacy_receipts() -> Result<()> {
    let signer = TenantGrantSigner::new(SecretString::new("test-key"));
    let tenant = TenantId::remote("rolling")?;
    let mut body = native_request();
    body["prompt"] = json!("handoff chain");
    for legacy in [false, true] {
        let mut sender = Fixture::new(600).await;
        let mut middle = Fixture::on_volume(600, sender.root.clone()).await;
        let mut last = Fixture::on_volume(600, sender.root.clone()).await;
        sender.grant = signer.issue(&tenant, "openai#2", 600);
        let first = sender.drain_during_round(&body).await;
        let token = first["handoff"].as_str().unwrap();
        let bytes = sender.store.read_scoped(SNAPSHOT)?;
        let mut pending: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(pending["grant_provider"], "openai#2");
        assert!(!String::from_utf8_lossy(&bytes).contains(sender.grant.expose()));
        if legacy {
            pending.as_object_mut().unwrap().remove("grant_provider");
            sender
                .store
                .replace_scoped(SNAPSHOT, &serde_json::to_vec(&pending)?)?;
        } else {
            for wrong in ["openai", "openai#3", "anthropic"] {
                middle.grant = signer.issue(&tenant, wrong, 600);
                let response = middle.post(Some(token), &body).send().await?;
                assert_eq!(response.status(), 409);
                assert_eq!(sender.store.read_scoped(SNAPSHOT)?, bytes);
                assert!(middle.issued.lock().unwrap().is_empty());
            }
        }

        // The same verified scope can use a new client token. Force another
        // yield and inspect both the new receipt and the actual proxy grants.
        let before = now_unix_s();
        middle.grant = signer.issue(&tenant, "openai#2", 700);
        let stream = middle
            .post(Some(token), &body)
            .header(STREAM_TURN_HEADER, "1")
            .send()
            .await?
            .error_for_status()?;
        middle.drain().await;
        middle.finish_round.notify_one();
        let second = terminal_body(stream).await;
        let token = second["handoff"].as_str().unwrap();
        let pending: Pending = serde_json::from_slice(&sender.store.read_scoped(SNAPSHOT)?)?;
        assert_eq!(
            pending.grant_provider.as_deref(),
            (!legacy).then_some("openai#2")
        );
        last.grant = signer.issue(&tenant, "openai#2", 800);
        last.finish_round.notify_one();
        let done = response_json(last.post(Some(token), &body)).await;
        assert_eq!(done["response"], "resumed:true:true");
        assert!(sender.store.read_optional(SNAPSHOT)?.is_none());
        let ttl = if legacy {
            FIXED_PROXY_GRANT_TTL_SECS
        } else {
            300
        };
        for leg in [&middle, &last] {
            let issued = leg.issued.lock().unwrap();
            assert_eq!(issued.len(), 1);
            assert_eq!(issued[0].0, "openai#2");
            assert!((before + ttl..=now_unix_s() + ttl).contains(&issued[0].1));
        }
    }
    Ok(())
}

#[tokio::test]
async fn legacy_handoff_keeps_original_policy_and_tool_state() {
    let f = Fixture::new(600).await;
    let request = native_request();
    // Older executors ignored the client's two opt-ins when decoding /turn.
    let mut saved = request.clone();
    let context = saved["context"].as_object_mut().unwrap();
    context.remove("feedback_enabled");
    context.remove("retry_recoverable_rate_limits");
    let pending = json!({"tenant":"rolling", "session":"session", "turn":"same-turn",
        "token":"receipt", "expires":now_unix_s()+120, "request":saved, "state":{"completed":1}});
    f.store
        .replace_scoped(SNAPSHOT, &serde_json::to_vec(&pending).unwrap())
        .unwrap();
    let resume = |body: &Value| f.post(Some("receipt"), body).send();
    for (key, value) in [
        ("submitting_client_env", json!("other")),
        ("allow_account_failover", json!(true)),
        ("route", json!({"model":"different"})),
        ("history", json!([])),
        ("worker_handles_tools", json!(true)),
    ] {
        let mut changed = request.clone();
        changed["context"][key] = value;
        assert_eq!(resume(&changed).await.unwrap().status(), 409, "{key}");
    }
    let response = resume(&request).await.unwrap();
    assert_eq!(response.status(), 200, "{}", response.text().await.unwrap());
    assert_eq!(
        response.json::<Value>().await.unwrap()["response"],
        "resumed:false:false"
    );
    assert_eq!(resume(&request).await.unwrap().status(), 409);
}

#[tokio::test]
async fn scoped_handoff_needs_the_original_saved_policy_before_consumption() {
    let f = Fixture::new(600).await;
    let mut original = native_request();
    original["context"]["tool_scope"] = json!({"only":["read"]});
    let first = f.drain_during_round(&original).await;
    let receipt = first["handoff"].as_str().unwrap();
    let resume = |body: &Value| f.post(Some(receipt), body).send();
    let mut wider = original.clone();
    wider["context"]["tool_scope"] = json!({"only":["read","write"]});
    assert_eq!(resume(&wider).await.unwrap().status(), 409);
    assert_eq!(resume(&native_request()).await.unwrap().status(), 409);

    // Simulate an older writer retaining the digest but dropping the scope.
    let bytes = f.store.read_scoped(SNAPSHOT).unwrap();
    let mut legacy: Value = serde_json::from_slice(&bytes).unwrap();
    legacy["request"]["context"]
        .as_object_mut()
        .unwrap()
        .remove("tool_scope");
    f.store
        .replace_scoped(SNAPSHOT, &serde_json::to_vec(&legacy).unwrap())
        .unwrap();
    assert_eq!(resume(&original).await.unwrap().status(), 409);
    assert!(f.store.read_optional(SNAPSHOT).unwrap().is_some());
    f.store.replace_scoped(SNAPSHOT, &bytes).unwrap();
    assert_eq!(resume(&original).await.unwrap().status(), 200);
    assert_eq!(resume(&original).await.unwrap().status(), 409);
}

#[tokio::test]
async fn handoff_binds_even_fields_the_draining_gateway_did_not_decode() {
    let f = Fixture::new(600).await;
    let mut original = native_request();
    original["context"]["future_policy"] = json!(true);
    let first = f.drain_during_round(&original).await;
    let receipt = first["handoff"].as_str().unwrap();
    let resume = |body: &Value| f.post(Some(receipt), body).send();
    let mut changed = original.clone();
    changed["context"]["feedback_enabled"] = json!(false);
    assert_eq!(resume(&changed).await.unwrap().status(), 409);
    assert_eq!(resume(&native_request()).await.unwrap().status(), 409);
    let result = resume(&original)
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(result["response"], "resumed:true:true");
    assert_eq!(resume(&original).await.unwrap().status(), 409);
}

#[tokio::test]
async fn first_inference_after_handoff_cannot_become_a_fresh_vault_retry() {
    let f = Fixture::new(600).await;
    let mut request = native_request();
    request["prompt"] = json!("missing after handoff");
    let first = f.drain_during_round(&request).await;
    let receipt = first["handoff"].as_str().unwrap();
    let response = f.post(Some(receipt), &request).send().await.unwrap();
    assert_eq!(response.status(), 409);
    let body = response.text().await.unwrap();
    assert!(body.contains(HOSTED_NO_REPLAY));
    assert!(body.ends_with(&VaultRouteError::Missing.to_string()));
    assert!(f.store.read_optional(SNAPSHOT).unwrap().is_none());
    assert_eq!(
        f.post(Some(receipt), &request)
            .send()
            .await
            .unwrap()
            .status(),
        409
    );
}

#[tokio::test]
async fn handoff_defers_when_client_grant_cannot_cover_reconnect() {
    let f = Fixture::new(60).await;
    let result = f.drain_during_round(&native_request()).await;
    assert_eq!(result["response"], "finished here");
    assert!(f.store.read_optional(SNAPSHOT).unwrap().is_none());
}

#[tokio::test]
async fn new_turn_on_draining_fallback_does_not_handoff_to_itself() {
    let f = Fixture::new(600).await;
    f.drain().await;
    f.finish_round.notify_one();
    let response = f.post(None, &native_request()).send().await.unwrap();
    assert_eq!(
        response.json::<Value>().await.unwrap()["response"],
        "finished here"
    );
    assert!(f.store.read_optional(SNAPSHOT).unwrap().is_none());
}

#[tokio::test]
async fn recovery_poll_before_tool_boundary_finishes_without_stranding_a_receipt() {
    let f = Fixture::new(600).await;
    let stream = f.start_round(&native_request()).await;
    f.drain().await;
    let pending = f
        .read("same-turn", "result")
        .header(RESPONSE_USAGE_HEADER, "1")
        .send()
        .await
        .unwrap();
    assert_eq!(pending.status(), 202);
    let pending = pending.text().await.unwrap();
    assert!(!pending.contains("handoff") && !pending.contains("response_usage"));
    f.finish_round.notify_one();
    let finished = terminal_body(stream).await;
    assert_eq!(finished["response_usage"]["input_tokens"], 31);
    let result = f.lookup("same-turn", "result").await;
    assert_eq!(result.status(), 200);
    assert_eq!(
        result.json::<Value>().await.unwrap()["response"],
        "finished here"
    );
    assert!(f.store.read_optional(SNAPSHOT).unwrap().is_none());
}

#[path = "handoff_upgrade_tests.rs"]
mod upgrade_tests;
