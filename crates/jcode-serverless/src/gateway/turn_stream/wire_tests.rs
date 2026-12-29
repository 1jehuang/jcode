use super::*;
use crate::auth_proxy::{GRANT_HEADER, TenantGrantSigner};
use crate::gateway::{
    GatewayHandlers, ServerlessGateway, TurnResult, cancellation::with_live_progress,
    live_event_reporter, live_text_reporter,
};
use crate::{SecretString, TenantId};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

#[tokio::test]
async fn negotiated_request_only_changes_delivery_after_admission() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let signer = TenantGrantSigner::new(SecretString::new("wire-test"));
    let grant = signer.issue(&TenantId::remote("wire-test")?, "anthropic", 60);
    let gateway = ServerlessGateway::start_with_handlers(
        "127.0.0.1:0".parse()?,
        root.path().to_owned(),
        "http://127.0.0.1:1".into(),
        signer,
        GatewayHandlers {
            turn_executor: Some(Arc::new(|_, _, _| {
                Box::pin(async {
                    live_text_reporter().unwrap()("hello");
                    live_event_reporter().unwrap()(LiveTurnEvent::Text {
                        text: "hello".into(),
                    });
                    Ok(TurnResult {
                        response: "hello".into(),
                        context: None,
                        usage: None,
                        served_account: None,
                    })
                })
            })),
            ..Default::default()
        },
    )
    .await?;
    let client = reqwest::Client::builder().no_proxy().build()?;
    let url = format!("http://{}/v1/sessions/session_wire/turn", gateway.addr());
    let post = || {
        client
            .post(&url)
            .header("x-jcode-turn-id", uuid::Uuid::new_v4().to_string())
            .header("x-jcode-stream-turn", "1")
            .json(&serde_json::json!({"prompt":"test","provider":"anthropic"}))
    };
    let unauthorized = post()
        .header(wire::TURN_HEADER, wire::TURN_OFFER)
        .send()
        .await?;
    assert!(!unauthorized.status().is_success());
    assert_ne!(unauthorized.headers()["content-type"], wire::TURN_MIME);
    let repeated = post()
        .header(GRANT_HEADER, grant.expose())
        .header(wire::TURN_HEADER, wire::TURN_OFFER)
        .header(wire::TURN_HEADER, wire::TURN_OFFER)
        .send()
        .await?;
    assert_eq!(repeated.status(), 400);
    for offer in [None, Some("form.v10"), Some(wire::TURN_OFFER)] {
        let mut req = post().header(GRANT_HEADER, grant.expose());
        if let Some(offer) = offer {
            req = req.header(wire::TURN_HEADER, offer);
        }
        let response = req.send().await?;
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["x-jcode-turn-result"], "v1");
        if offer != Some(wire::TURN_OFFER) {
            assert_eq!(response.headers()["content-type"], Format::Sse.mime());
            assert!(response.text().await?.contains("data: "));
            continue;
        }
        assert_eq!(response.headers()["content-type"], wire::TURN_MIME);
        let bytes = response.bytes().await?;
        let mut input = &bytes[..];
        let (tag, data) = wire::take(&mut input, wire::Channel::Turn, 1024)?;
        assert_eq!(
            wire::turn(tag, data)?,
            wire::Turn::Text {
                text: "hello",
                legacy: true
            }
        );
        let (tag, data) = wire::take(&mut input, wire::Channel::Turn, 4096)?;
        let wire::Turn::End { status, body } = wire::turn(tag, data)? else {
            panic!("missing terminal")
        };
        assert_eq!(status, "200 OK");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(body)?["response"],
            "hello"
        );
        assert!(input.is_empty());
    }
    Ok(())
}

#[test]
fn compact_deltas_never_change_offsets_or_discard_sparse_metadata() -> anyhow::Result<()> {
    let live = Arc::new(LiveProgress::default());
    let mut sender = Emitter::with_format(live.clone(), Format::Form);
    for (delta, events, expected) in [
        ("a", vec![], vec![Tag::Plain]),
        (
            "",
            vec![LiveTurnEvent::Text { text: "a".into() }],
            vec![Tag::TextEvent],
        ),
        (
            "π\n\0b",
            vec![
                LiveTurnEvent::Text {
                    text: "π\n\0".into(),
                },
                LiveTurnEvent::Reasoning { text: "r".into() },
                LiveTurnEvent::Text { text: "b".into() },
            ],
            vec![Tag::Text, Tag::Reasoning, Tag::Text],
        ),
        (
            "changed",
            vec![LiveTurnEvent::Text {
                text: "other".into(),
            }],
            vec![Tag::Progress],
        ),
    ] {
        live.update(|p| {
            p.text.push_str(delta);
            p.events.extend(events);
            p.seq += 1;
        });
        let bytes = sender.progress_frames()?.unwrap();
        let mut input = bytes.as_slice();
        for tag in expected {
            assert_eq!(wire::take(&mut input, wire::Channel::Turn, 1024)?.0, tag);
        }
        assert!(input.is_empty());
    }
    live.update(|p| {
        p.text.push('x');
        p.events.push(LiveTurnEvent::Text { text: "x".into() });
        p.execution_environments = Some(vec![]);
        p.committed = true;
        p.input_tokens = Some(12);
        p.seq += 1;
    });
    let bytes = sender.progress_frames()?.unwrap();
    let (tag, data) = wire::take(&mut bytes.as_slice(), wire::Channel::Turn, 1024)?;
    assert_eq!(tag, Tag::Progress);
    let meta: serde_json::Value = serde_json::from_slice(data)?;
    assert_eq!(meta["execution_environments"], serde_json::json!([]));
    assert_eq!(meta["events"][0]["text"], "x");
    assert_eq!(meta["committed"], true);
    assert_eq!(meta["input_tokens"], 12);
    assert!(sender.progress_frames()?.is_none());
    Ok(())
}

// The second token becomes available immediately after the peer receives the
// first. Keep the turn alive until the second arrives: completion flushes early.
async fn sample(format: Format) -> anyhow::Result<(u128, usize)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let socket = TcpStream::connect(listener.local_addr()?).await?;
    let (mut server, _) = listener.accept().await?;
    server.set_nodelay(true)?; // isolate the emitter, hold TCP settings fixed
    let mut peer = BufReader::new(socket);
    let mut output = Vec::new();
    let live = Arc::new(LiveProgress::default());
    let mut sender = Emitter::with_format(live.clone(), format);
    let ack = tokio::sync::Notify::new();
    let turn = with_live_progress(live, async {
        let report = live_text_reporter().unwrap();
        let event = live_event_reporter().unwrap();
        for part in ["alpha", "bravo"] {
            report(part);
            event(LiveTurnEvent::Text { text: part.into() });
            ack.notified().await;
        }
    });
    let receive = async {
        let mut sent = std::time::Instant::now();
        for part in ["alpha", "bravo"] {
            if format == Format::Form {
                let mut frame = [0; wire::HEADER_LEN + 5];
                peer.read_exact(&mut frame).await?;
                let (tag, data) = wire::take(&mut frame.as_slice(), wire::Channel::Turn, 5)?;
                assert_eq!((tag, data), (Tag::Text, part.as_bytes()));
                output.extend_from_slice(&frame);
            } else {
                let mut line = String::new();
                peer.read_line(&mut line).await?;
                let body: serde_json::Value =
                    serde_json::from_str(line.strip_prefix("data: ").unwrap())?;
                assert_eq!(body["events"][0]["text"], part);
                assert_eq!(body["text"], part);
                peer.read_line(&mut line).await?;
                output.extend_from_slice(line.as_bytes());
            }
            if part == "alpha" {
                sent = std::time::Instant::now();
            }
            ack.notify_one();
        }
        Ok::<_, anyhow::Error>((sent.elapsed().as_micros(), output.len()))
    };
    let (_, sample) = timeout(Duration::from_secs(5), async {
        tokio::join!(sender.drive(&mut server, turn), receive)
    })
    .await?;
    sample
}

#[tokio::test]
#[ignore = "paired synthetic TCP stream benchmark"]
async fn benchmark_form_stream() -> anyhow::Result<()> {
    let mut times = [vec![], vec![]];
    let mut sizes = [0; 2];
    for i in 0..11 {
        for side in [i % 2, 1 - i % 2] {
            let (us, n) = sample([Format::Sse, Format::Form][side]).await?;
            times[side].push(us);
            sizes[side] = n;
        }
    }
    for (idx, mut samples) in times.into_iter().enumerate() {
        samples.sort_unstable();
        println!(
            "{:?}: two deltas bytes={}, next delta median_us={}, samples_us={samples:?}",
            [Format::Sse, Format::Form][idx],
            sizes[idx],
            samples[5]
        );
    }
    assert!(sizes[1] < sizes[0]);
    Ok(())
}
