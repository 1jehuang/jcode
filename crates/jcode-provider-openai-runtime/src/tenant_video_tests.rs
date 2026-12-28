use super::*;
use jcode_base::message::video::{self as media, Reader, SUBMITTER};
use jcode_provider_openai::request::video_id;
use tokio::time::timeout;

const CLIP: &str = "AAAAGGZ0eXBpc29tAAAAAGlzb21tcDQy";
const FRAME: &str = "data:image/jpeg;base64,/9j/2Q==";
const AUDIO: &str = "data:audio/wav;base64,UklGRg==";

struct Fixture;

#[async_trait]
impl Reader for Fixture {
    async fn sample(&self, mime: &str, data: &str, call: Option<&Value>) -> Result<Value> {
        assert_eq!((mime, data), ("video/mp4", CLIP));
        let frames = json!([{"timestamp_seconds":1.25, "image_url":FRAME}]);
        Ok(match call {
            None => frames,
            Some(item) if item["type"] == "video_metadata_call" => {
                json!({"width":64,"height":48,"source_fps":4.0,"duration_seconds":2.0,"has_audio":true})
            }
            Some(item) => {
                assert_eq!(item["type"], "video_read_call");
                assert_eq!(item["compression"], 0.05);
                json!({"frames":frames, "audio":{"start_seconds":1.0, "audio_url":AUDIO}})
            }
        })
    }
}

fn input() -> [ChatMessage; 1] {
    [ChatMessage::user_with_images(
        "explain",
        vec![
            ("image/png".into(), "aGk=".into()),
            ("video/mp4".into(), CLIP.into()),
        ],
    )]
}

fn provider(oauth: bool, endpoint: String) -> TenantOpenAIProvider {
    let mut route = spec(oauth);
    route.endpoint = Some(endpoint);
    route.model = "gpt-6.3-astra".into();
    route.allow_model_fallback = true;
    TenantOpenAIProvider::new(route).unwrap()
}

fn metadata() -> Value {
    json!({"type":"video_metadata_call", "execution":"client", "video_id":video_id(CLIP), "id":"meta", "call_id":"c1"})
}

fn done(output: Value) -> String {
    let envelope = json!({"type":"response.completed", "response":{"status":"completed", "model":"gpt-6.3-astra", "output":output, "usage":{"input_tokens":12,"output_tokens":3,"input_tokens_details":{"cached_tokens":4}}}});
    format!("data: {envelope}\n\n")
}

async fn run(provider: &TenantOpenAIProvider) -> Result<Vec<StreamEvent>> {
    run_messages(provider, &input()).await
}

async fn run_messages(
    provider: &TenantOpenAIProvider,
    messages: &[ChatMessage],
) -> Result<Vec<StreamEvent>> {
    run_with_reader(provider, messages, Arc::new(Fixture)).await
}

async fn run_with_reader(
    provider: &TenantOpenAIProvider,
    messages: &[ChatMessage],
    reader: Arc<dyn Reader>,
) -> Result<Vec<StreamEvent>> {
    use futures::TryStreamExt;
    assert!(provider.supports_video_input());
    // The task-local ends before the spawned HTTP loop makes its first read.
    let stream = SUBMITTER
        .scope(
            reader,
            provider.complete(messages, &[], "instructions", None),
        )
        .await?;
    timeout(Duration::from_secs(10), stream.try_collect())
        .await
        .unwrap()
}

const PRIVATE: &str = "AAAAGGZ0eXBpc29tAAAAAGlzb21tcDQz";

enum FailedPreview {
    Decode,
    Unknown,
    Malformed,
}

#[async_trait]
impl Reader for FailedPreview {
    async fn sample(&self, mime: &str, data: &str, call: Option<&Value>) -> Result<Value> {
        assert!(call.is_none());
        if data != PRIVATE {
            return Fixture.sample(mime, data, call).await;
        }
        match self {
            Self::Decode => Err(anyhow::Error::new(media::PreviewUnavailable::Decode)
                .context("private decoder diagnostic")),
            Self::Unknown => anyhow::bail!("private decoder diagnostic"),
            Self::Malformed => Ok(json!([])),
        }
    }
}

fn private_input() -> ChatMessage {
    ChatMessage::user_with_images("inspect", vec![("video/mp4".into(), PRIVATE.into())])
}

#[tokio::test]
async fn codex_optional_preview_failure_sends_once_without_private_media() {
    let call: ChatMessage = serde_json::from_value(json!({"role":"assistant", "content":[
        {"type":"tool_use","id":"read1","name":"read","input":{"path":"captioned.mp4"}}
    ]}))
    .unwrap();
    let mut result = ChatMessage::tool_result("read1", "finished captioned MP4", false);
    result.content.push(private_input().content[0].clone());
    let tool = vec![input()[0].clone(), call, result];
    let mut replay = tool.clone();
    replay.push(ChatMessage::user("continue"));
    for messages in [tool, replay, vec![private_input(), input()[0].clone()]] {
        let (url, server) = mock(200, done(json!([]))).await;
        let events = run_with_reader(
            &provider(true, url),
            &messages,
            Arc::new(FailedPreview::Decode),
        )
        .await
        .unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(
                    e,
                    StreamEvent::ConnectionPhase {
                        phase: jcode_message_types::ConnectionPhase::SendingRequest
                    }
                ))
                .count(),
            1
        );
        assert!(events.iter().any(|e| matches!(e, StreamEvent::StatusDetail { detail } if detail == media::PREVIEW_OMITTED)));
        assert!(events.iter().any(
            |e| matches!(e, StreamEvent::StatusDetail { detail } if detail == media::PREVIEW)
        ));
        let (_, body) = server.await.unwrap();
        let wire = body.to_string();
        for secret in [
            PRIVATE,
            CLIP,
            "private decoder diagnostic",
            "input_video_reference",
        ] {
            assert!(!wire.contains(secret));
        }
        assert_eq!(wire.matches("Video preview unavailable").count(), 1);
        assert!(wire.contains(FRAME) && wire.contains("data:image/png;base64,aGk="));
        if messages.len() > 2 {
            assert!(
                body["input"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["type"] == "function_call_output"
                        && item["output"] == "finished captioned MP4")
            );
        }
    }
}

#[tokio::test]
async fn codex_video_preview_all_omitted_never_claims_to_have_sampled_frames() {
    let (url, server) = mock(200, done(json!([]))).await;
    let events = run_with_reader(
        &provider(true, url),
        &[private_input(), ChatMessage::user("continue")],
        Arc::new(FailedPreview::Decode),
    )
    .await
    .unwrap();
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, StreamEvent::StatusDetail { detail } if detail == media::PREVIEW))
    );
    let omitted = events.iter().position(|e| matches!(e, StreamEvent::StatusDetail { detail } if detail == media::PREVIEW_OMITTED)).unwrap();
    let sending = events
        .iter()
        .position(|e| {
            matches!(
                e,
                StreamEvent::ConnectionPhase {
                    phase: jcode_message_types::ConnectionPhase::SendingRequest
                }
            )
        })
        .unwrap();
    assert!(omitted < sending);
    let (_, body) = server.await.unwrap();
    assert!(!body.to_string().contains("input_image"));
    assert!(body.to_string().contains("Video preview unavailable"));
}

#[tokio::test]
async fn codex_fresh_or_unclassified_preview_failure_never_sends() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = provider(
        true,
        format!("http://{}/responses", listener.local_addr().unwrap()),
    );
    for (reader, last) in [
        (FailedPreview::Decode, private_input()),
        (
            FailedPreview::Decode,
            ChatMessage::user("<system-reminder>internal</system-reminder>"),
        ),
        (FailedPreview::Unknown, ChatMessage::user("continue")),
        (FailedPreview::Malformed, ChatMessage::user("continue")),
    ] {
        let messages = [private_input(), last];
        assert!(
            run_with_reader(&api, &messages, Arc::new(reader))
                .await
                .is_err()
        );
    }
    assert!(
        timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn native_video_stateless_sse_preserves_items_usage_and_order() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = provider(
        false,
        format!("http://{}/responses", listener.local_addr().unwrap()),
    );
    let reasoning = json!({"type":"reasoning","id":"rs","encrypted_content":"opaque","summary":[]});
    let metadata = metadata();
    let read = json!({"type":"video_read_call","id":"read","call_id":"c2","video_id":video_id(CLIP),"execution":"client","status":"completed","frames":{"fps":2},"compression":0.05,"start_seconds":1,"end_seconds":2,"modalities":["frames","audio"]});
    let frames = [
        done(json!([reasoning, metadata])),
        // A compatible server may omit response.output. Fall back to item.done.
        format!(
            "data: {}\n\n{}",
            json!({"type":"response.output_item.done","item":read}),
            done(Value::Null)
        ),
        format!(
            "data: {}\n\n{}",
            json!({"type":"response.output_text.delta","delta":"answer"}),
            done(json!([]))
        ),
    ];
    let server = tokio::spawn(async move {
        let mut requests = vec![];
        for frame in frames {
            requests.push(serve(&listener, 200, &frame, 0).await.1);
        }
        requests
    });
    let events = run(&api).await.unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, StreamEvent::MessageEnd { .. }))
            .count(),
        1
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, StreamEvent::TextDelta(t) if t == "answer"))
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, StreamEvent::ToolUseStart { .. }))
    );
    assert!(events.iter().any(|e| matches!(
        e,
        StreamEvent::TokenUsage {
            input_tokens: Some(36),
            output_tokens: Some(9),
            cache_read_input_tokens: Some(12),
            ..
        }
    )));
    let requests = server.await.unwrap();
    for body in &requests {
        assert_eq!(body["store"], false);
        assert_eq!(body["model"], "gpt-6.3-astra");
        assert!(body.get("previous_response_id").is_none());
        assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
        assert_eq!(body["tools"], requests[0]["tools"]);
        assert_eq!(
            body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|t| t["type"] == "video_read")
                .collect::<Vec<_>>(),
            vec![&json!({"type":"video_read","execution":"client"})]
        );
        assert!(!body.to_string().contains(CLIP));
        let parts = &body["input"][1]["content"];
        assert_eq!(parts[0]["type"], "input_image");
        assert_eq!(
            parts[1],
            json!({"type":"input_video_reference", "execution":"client", "video_id":video_id(CLIP)})
        );
        assert_eq!(parts[2]["text"], "explain");
    }
    let items = &requests[2]["input"];
    assert_eq!(items[2], reasoning);
    assert_eq!(items[3], metadata);
    assert_eq!(items[4]["type"], "video_metadata_call_output");
    assert_eq!(items[4]["call_id"], "c1");
    assert_eq!(items[4]["output"]["has_audio"], true);
    assert!(items[4].get("status").is_none());
    assert_eq!(items[5], read);
    assert_eq!(items[6]["type"], "video_read_call_output");
    assert_eq!(items[6]["status"], "completed");
    assert_eq!(items[6]["call_id"], "c2");
    assert_eq!(items[6]["output"]["frames"][0]["image_url"], FRAME);
    assert_eq!(items[6]["output"]["audio"]["audio_url"], AUDIO);
}

#[tokio::test]
async fn persistent_rejection_after_a_video_read_does_not_replay() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = provider(
        false,
        format!("http://{}/responses", listener.local_addr().unwrap()),
    );
    api.set_reasoning_effort("persistent").unwrap();
    let server = tokio::spawn(async move {
        let first = serve(&listener, 200, &done(json!([metadata()])), 0).await.1;
        assert!(persistent_reasoning::enabled(&first));
        serve(&listener, 400, persistent::SWITCH_REJECTION, 0)
            .await
            .1
    });
    let error = run(&api).await.unwrap_err();
    assert!(
        error.to_string().contains(persistent::SWITCH_REJECTION),
        "{error}"
    );
    let continued = server.await.unwrap();
    assert_eq!(continued["input"][3]["type"], "video_metadata_call_output");
}

#[tokio::test]
async fn codex_video_preview_is_labelled_and_preserves_mixed_input() {
    let (endpoint, server) = mock(200, sse()).await;
    let events = run(&provider(true, endpoint)).await.unwrap();
    assert!(events.iter().any(
        |e| matches!(e, StreamEvent::StatusDetail {detail} if detail.contains("without audio"))
    ));
    let (_, body) = server.await.unwrap();
    let user = body["input"].as_array().unwrap().last().unwrap();
    assert_eq!(user["role"], "user");
    let parts = &user["content"];
    assert_eq!(parts[0]["image_url"], "data:image/png;base64,aGk=");
    assert!(parts[1]["text"].as_str().unwrap().contains("without audio"));
    assert_eq!(parts[2]["text"], "[1.250s]");
    assert_eq!(parts[3]["image_url"], FRAME);
    assert_eq!(parts[5]["text"], "explain");
    for pattern in [CLIP, "video_read", "input_video_reference", "audio_url"] {
        assert!(!body.to_string().contains(pattern));
    }
}

#[tokio::test]
async fn codex_legacy_video_uses_preview_on_first_send_and_replay() {
    let legacy = json!({"role":"user", "content":[
        {"type":"image", "media_type":"video/mp4", "data":CLIP},
        {"type":"text", "text":"[video 1]"}
    ]});
    for replay in [false, true] {
        let mut messages = vec![serde_json::from_value(legacy.clone()).unwrap()];
        if replay {
            messages.push(ChatMessage::user("what changed?"));
        }
        let (endpoint, server) = mock(200, sse()).await;
        run_messages(&provider(true, endpoint), &messages)
            .await
            .unwrap();
        let (_, body) = server.await.unwrap();
        let user = body["input"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "user")
            .unwrap();
        let parts = &user["content"];
        assert_eq!(parts[1]["text"], "[1.250s]");
        assert_eq!(parts[2]["image_url"], FRAME);
        assert_eq!(parts[4]["text"], "[video 1]");
        assert!(!body.to_string().contains(CLIP));
    }
}

#[tokio::test]
async fn video_rejects_unbound_readers_and_unknown_or_repeated_references() {
    let api = provider(false, "http://127.0.0.1:1/responses".into());
    let error = api.complete(&input(), &[], "", None).await.err().unwrap();
    assert!(error.to_string().contains("connected Jcode client"));
    let mut invalid = metadata();
    invalid["video_id"] = "file:///not-an-attachment".into();
    for (items, expected) in [
        (json!([invalid]), "Unknown video"),
        (json!([metadata(), metadata()]), "Duplicate video"),
    ] {
        let (url, server) = mock(200, done(items)).await;
        let error = run(&provider(false, url)).await.unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
        assert!(!error.to_string().contains("file:///"));
        server.await.unwrap();
    }
}

#[tokio::test]
async fn invalid_video_metadata_never_becomes_a_provider_request() {
    struct LegacyReader(Value);
    #[async_trait]
    impl Reader for LegacyReader {
        async fn sample(&self, _: &str, _: &str, call: Option<&Value>) -> Result<Value> {
            assert_eq!(call.unwrap()["type"], "video_metadata_call");
            Ok(self.0.clone())
        }
    }
    for output in [
        json!("private diagnostic"),
        json!({"width":64,"height":48,"has_audio":false}),
        json!({"width":64,"height":48,"has_audio":true,"source_fps":0,"duration_seconds":2}),
    ] {
        let (url, server) = mock(200, done(json!([metadata()]))).await;
        let stream = SUBMITTER
            .scope(
                Arc::new(LegacyReader(output)),
                provider(false, url).complete(&input(), &[], "", None),
            )
            .await
            .unwrap();
        let events = timeout(Duration::from_secs(5), stream.collect::<Vec<_>>())
            .await
            .unwrap();
        let failure = events.last().unwrap().as_ref().unwrap_err().to_string();
        assert!(failure.contains("video metadata"), "{failure}");
        assert!(!failure.contains("private") && !failure.contains(CLIP));
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(
                    e,
                    Ok(StreamEvent::ConnectionPhase {
                        phase: jcode_message_types::ConnectionPhase::SendingRequest
                    })
                ))
                .count(),
            1
        );
        server.await.unwrap();
    }
}

#[tokio::test]
async fn dropping_the_video_stream_cancels_a_pending_worker_read() {
    struct Wait(
        Arc<tokio::sync::Notify>,
        std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    );
    #[async_trait]
    impl Reader for Wait {
        async fn sample(&self, _: &str, _: &str, _: Option<&Value>) -> Result<Value> {
            let _dropped = self.1.lock().unwrap().take().unwrap();
            self.0.notify_one();
            std::future::pending().await
        }
    }
    let (endpoint, server) = mock(200, done(json!([metadata()]))).await;
    let started = Arc::new(tokio::sync::Notify::new());
    let (tx, rx) = tokio::sync::oneshot::channel();
    let worker = Arc::new(Wait(started.clone(), std::sync::Mutex::new(Some(tx))));
    let stream = SUBMITTER
        .scope(
            worker,
            provider(false, endpoint).complete(&input(), &[], "", None),
        )
        .await
        .unwrap();
    timeout(Duration::from_secs(5), started.notified())
        .await
        .unwrap();
    drop(stream);
    timeout(Duration::from_secs(2), rx)
        .await
        .unwrap()
        .unwrap_err();
    server.await.unwrap();
}
