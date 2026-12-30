//! Direct phone speech uses the turn's progress stream, not a device worker.
use super::*;
use crate::message::ContentBlock;
use jcode_serverless::gateway::CAPABILITIES_HEADER;
use tokio::sync::Notify;

const ACK: &str = "I'm checking.";
const SPOKEN: &str = "The report is ready.";

#[derive(Clone)]
struct Model {
    driver: Arc<native::Driver>,
    received_ack: Arc<Notify>,
}

#[async_trait]
impl Provider for Model {
    fn name(&self) -> &str {
        "mock-mobile-voice"
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }

    async fn complete(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        system: &str,
        resume: Option<&str>,
    ) -> Result<EventStream> {
        // Only the first request (two speak calls and its final answer) opted in.
        let round = self.driver.observed.lock().unwrap().len();
        let voice = round < 3;
        ensure!(system.contains(&system_prompt(false)), "lost mobile prompt");
        ensure!(system.contains("## Jarvis root coordination") == voice);
        ensure!(system.contains("## Jarvis voice interaction") == voice);
        ensure!(!system.contains("## Always-listening variant"));
        ensure!(tools.iter().any(|t| t.name == "speak") == voice);
        if voice {
            ensure!(system.contains(crate::jarvis_voice::SYSTEM_PROMPT_APPEND));
        }
        if matches!(round, 1 | 2) {
            let (id, text) = if round == 1 {
                ("route_0", ACK)
            } else {
                ("route_1", SPOKEN)
            };
            let receipt = messages
                .iter()
                .flat_map(|m| &m.content)
                .find_map(|block| match block {
                    ContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        is_error: None | Some(false),
                        ..
                    } if tool_use_id == id => Some(content),
                    _ => None,
                })
                .context("missing successful speak result")?;
            ensure!(receipt.contains(text) && receipt.contains("playback is not confirmed"));
        }
        if round == 1 {
            // A gateway that buffers speech until TurnDone cannot pass this gate.
            timeout(Duration::from_secs(10), self.received_ack.notified()).await?;
        }
        self.driver.complete(messages, tools, system, resume).await
    }
}

#[tokio::test]
async fn mobile_voice_is_scoped_to_the_opted_in_stream() -> Result<()> {
    let _guard = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let root = tempfile::tempdir()?;
    let signer = TenantGrantSigner::new(SecretString::new("mobile-voice-test"));
    let grant = signer.issue(&TenantId::remote("voice-owner")?, "anthropic", 120);
    let driver = Arc::new(native::Driver::default());
    driver.steps.lock().unwrap().extend([
        ("speak", json!({"text":ACK})),
        ("speak", json!({"text":SPOKEN})),
    ]);
    let received_ack = Arc::new(Notify::new());
    let provider = Arc::new(Model {
        driver: driver.clone(),
        received_ack: received_ack.clone(),
    });
    let guest = Arc::new(Fixture::default());
    let gateway = super::super::super::start_gateway_with(
        "127.0.0.1:0".parse()?,
        root.path().into(),
        "http://127.0.0.1:1".into(),
        signer,
        Arc::new(move |_, _| Ok(provider.clone())),
        Arc::new(|token| {
            Box::pin(async move {
                ensure!(token == "phone-account");
                TenantId::remote("voice-owner")
            })
        }),
        Arc::new(Pool {
            connector: guest.clone(),
            ..Default::default()
        }),
    )
    .await?;
    let base = format!("http://{}/v1/mobile", gateway.addr());
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(20))
        .build()?;
    let created: Value = client
        .post(format!("{base}/cloud"))
        .header(GRANT_HEADER, grant.expose())
        .json(&json!({"req":"create_session"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let id = created["event"]["session"]["session_id"]
        .as_str()
        .context("missing session")?;
    // Reuse the session, not the turn ID. A near match is not an opt-in either.
    let mut calls = 0;
    for (caps, content, voice) in [
        ("turns.v1, mobile.voice.v1", "Is it ready?", true),
        ("turns.v1", "Show the report", false),
        ("turns.v1,mobile.voice.v10", "Show the totals", false),
    ] {
        let mut response = client
            .post(format!("{base}/turn"))
            .header(GRANT_HEADER, grant.expose())
            .bearer_auth("phone-account")
            .header(CAPABILITIES_HEADER, caps)
            .header(STREAM_TURN_HEADER, "1")
            .header(TURN_ID_HEADER, uuid::Uuid::new_v4().to_string())
            .json(&json!({"req":"send_message","session_id":id,"content":content}))
            .send()
            .await?
            .error_for_status()?;
        let mut frames = Vec::new();
        let mut line = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            for part in chunk.split_inclusive(|&b| b == b'\n') {
                line.extend_from_slice(part);
                if line.ends_with(b"\n") {
                    if let Some(data) = line.strip_prefix(b"data: ") {
                        let frame: Value = serde_json::from_slice(data)?;
                        if frame["mobile_speech"] == json!([ACK]) {
                            received_ack.notify_one();
                        }
                        frames.push(frame);
                    }
                    line.clear();
                }
            }
        }
        let (end, progress) = frames.split_last().context("missing SSE frames")?;
        assert_eq!(end["type"], "end");
        assert_eq!(end["status"], "200 OK", "{end}");
        assert!(end.get("mobile_speech").is_none());
        let body: Value = serde_json::from_str(end["body"].as_str().context("missing body")?)?;
        assert_eq!(body["response"], "done");
        assert!(body.get("mobile_speech").is_none());
        calls += if voice { 3 } else { 1 };
        assert_eq!(driver.observed.lock().unwrap().len(), calls);
        let mut speech = Vec::new();
        for frame in progress {
            assert_eq!(frame["type"], "progress");
            for event in frame["events"].as_array().into_iter().flatten() {
                assert_ne!(event["kind"], "mobile_speech");
                assert!(event.get("mobile_speech").is_none());
            }
            if let Some(batch) = frame.get("mobile_speech") {
                assert!(frame["seq"].as_u64().is_some_and(|n| n > 0));
                speech.push(batch.clone());
            }
        }
        if voice {
            assert_eq!(speech, [json!([ACK]), json!([SPOKEN])]);
        } else {
            assert!(
                speech.is_empty(),
                "unexpected speech for {caps}: {speech:?}"
            );
        }
    }
    assert_eq!(guest.opens.load(Ordering::SeqCst), 0);
    Ok(())
}
