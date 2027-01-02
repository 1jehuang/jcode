use super::*;
use serde_json::json;
use tokio::io::{duplex, split};
use tokio::time::{Duration, timeout};

fn call(id: u64) -> Frame {
    Frame::Call {
        id,
        name: "bash".into(),
        input: json!({"command":"fixture only", "intent":"Check tests", "timeout":30000}),
        session_id: "fixture::session-abc".into(),
        message_id: "message_123".into(),
        tool_call_id: "call_456".into(),
        working_dir: Some("/workspace/project".into()),
        bash_terminal_v1: Some(30_000),
        outer_handoff: false,
    }
}

fn result(id: u64, output: &str, error: Option<&str>) -> Frame {
    Frame::Result {
        id,
        output: output.into(),
        title: None,
        metadata: None,
        images: vec![],
        error: error.map(str::to_owned),
    }
}

#[tokio::test]
async fn fragmented_and_coalesced_frames_preserve_the_full_rpc() -> Result<()> {
    let id = u64::MAX;
    let data = "\0utf8 🌱\r\n\"embedded\"\\text";
    let chunk = |stream: &str| Frame::OutputChunk {
        id,
        stream: stream.into(),
        data: data.into(),
    };
    let infer = |event, input_includes_cache| Frame::InferEvent {
        id,
        event: Box::new(event),
        input_includes_cache,
    };
    let mut owned = call(id);
    if let Frame::Call { outer_handoff, .. } = &mut owned {
        *outer_handoff = true;
    }
    let frames = [
        (Tag::Call, call(id)),
        (Tag::WorkerJson, owned),
        (Tag::WorkerJson, Frame::HandoffRequest { id }),
        (
            Tag::InferText,
            infer(StreamEvent::TextDelta(data.into()), None),
        ),
        (
            Tag::InferInput,
            infer(StreamEvent::ToolInputDelta(data.into()), None),
        ),
        (
            Tag::InferThinking,
            infer(StreamEvent::ThinkingDelta(data.into()), None),
        ),
        (
            Tag::InferSignature,
            infer(StreamEvent::ThinkingSignatureDelta(data.into()), None),
        ),
        (
            Tag::WorkerJson,
            infer(StreamEvent::TextDelta(data.into()), Some(false)),
        ),
        (
            Tag::WorkerJson,
            infer(
                StreamEvent::ToolInputDeltaFor {
                    id: "k".into(),
                    delta: data.into(),
                },
                None,
            ),
        ),
        (Tag::Stdout, chunk("stdout")),
        (Tag::Stderr, chunk("stderr")),
        (Tag::WorkerJson, chunk("other")),
        (Tag::Result, result(id, data, None)),
        (Tag::Error, result(id, "", Some(data))),
        (Tag::Result, result(id, "", None)),
        (
            Tag::Receipt,
            Frame::Result {
                id,
                output: data.into(),
                title: Some("partial".into()),
                metadata: Some(json!({"exit_code":null, "values":[1,2]})),
                images: vec![WireImage {
                    media_type: "image/png".into(),
                    data: "YWJj".into(),
                    label: Some("x".into()),
                }],
                error: Some("failed".into()),
            },
        ),
        (Tag::Ping, Frame::EnvPing { id }),
        (Tag::Pong, Frame::EnvPong { id }),
        (Tag::Cancel, Frame::Cancel { id }),
        (
            Tag::WorkerJson,
            Frame::InferReceipt {
                id,
                request_id: "callback".into(),
                content: data.into(),
                is_error: true,
            },
        ),
    ];
    let mut all = Vec::new();
    for (expected, frame) in &frames {
        let mut encoded = Vec::new();
        Wire::FormV1.encode(frame, &mut encoded)?;
        let mut input = encoded.as_slice();
        let (tag, payload) = jcode_form_wire::take(&mut input, Channel::Worker, MAX_FRAME)?;
        assert_eq!(tag, *expected);
        assert!(input.is_empty());
        if tag != Tag::WorkerJson {
            assert_eq!(&payload[..8], &id.to_be_bytes());
        }
        all.extend_from_slice(&encoded);
    }
    for capacity in [1, all.len()] {
        let (mut tx, rx) = duplex(capacity);
        let mut reader = BufReader::new(rx);
        let send = async {
            tx.write_all(&all).await?;
            tx.shutdown().await
        };
        let receive = async {
            for (_, expected) in &frames {
                let received = Wire::FormV1.read(&mut reader).await?.unwrap();
                assert_eq!(
                    serde_json::to_value(received)?,
                    serde_json::to_value(expected)?
                );
            }
            assert!(Wire::FormV1.read(&mut reader).await?.is_none());
            Ok::<_, anyhow::Error>(())
        };
        let (sent, received) = timeout(Duration::from_secs(5), async {
            tokio::join!(send, receive)
        })
        .await?;
        sent?;
        received?;
    }
    Ok(())
}

#[tokio::test]
async fn large_text_stops_at_the_frame_boundary() -> Result<()> {
    let output = "λ\n".repeat(64 * 1024);
    let mut payload = Vec::new();
    Wire::FormV1.encode(&result(17, &output, None), &mut payload)?;
    let truncated = &payload[..payload.len() - 1];
    assert!(
        Wire::FormV1
            .read(&mut BufReader::new(truncated))
            .await
            .is_err()
    );
    let mut next = Vec::new();
    Wire::FormV1.encode(&Frame::EnvPong { id: 18 }, &mut next)?;
    payload.extend_from_slice(&next);
    let mut reader = BufReader::new(payload.as_slice());
    assert!(
        matches!(Wire::FormV1.read(&mut reader).await?, Some(Frame::Result { id: 17, output: data, .. }) if data == output)
    );
    assert!(matches!(
        Wire::FormV1.read(&mut reader).await?,
        Some(Frame::EnvPong { id: 18 })
    ));
    Ok(())
}

#[tokio::test]
async fn malformed_payloads_fail_without_sniffing_or_diagnostics_leaks() -> Result<()> {
    let mut valid = Vec::new();
    Wire::FormV1.encode(&call(42), &mut valid)?;
    for at in 1..valid.len() {
        assert!(
            Wire::FormV1
                .read(&mut BufReader::new(&valid[..at]))
                .await
                .is_err()
        );
    }
    let bad = |tag, tail: &[u8]| {
        let mut frame = encode_header(tag, 8 + tail.len()).unwrap().to_vec();
        frame.extend_from_slice(&42u64.to_be_bytes());
        frame.extend_from_slice(tail);
        frame
    };
    for input in [
        vec![0xff, 0, 0, 0, 0],
        vec![Tag::Cancel as u8, 0, 0, 0, 9],
        encode_header(Tag::Result, MAX_FRAME)?.to_vec(),
        encode_header(Tag::Heartbeat, 0)?.to_vec(),
        bad(Tag::Call, br#"["private-canary"]"#),
        bad(Tag::Receipt, b"\xff\xff\xff\xffx"),
        bad(Tag::Receipt, b"\x00\x00\x00\x01["),
        bad(Tag::Stdout, b"private-canary\xff"),
        bad(Tag::WorkerJson, b"private-canary"),
        b"{\"type\":\"env_ping\",\"id\":42}\n".to_vec(),
    ] {
        let error = Wire::FormV1
            .read(&mut BufReader::new(input.as_slice()))
            .await
            .err()
            .unwrap();
        assert!(!format!("{error:#}").contains("private-canary"));
    }
    Ok(())
}

#[tokio::test]
async fn stdio_probe_is_the_only_switch_and_keeps_its_request_id_reserved() -> Result<()> {
    let root = tempfile::tempdir()?;
    for offered in [false, true] {
        let (peer, worker) = duplex(4096);
        let (reader, writer) = split(worker);
        let task = tokio::spawn(worker::run_worker_inner(reader, writer, false));
        let mut peer = BufReader::new(peer);
        let mut bytes = Vec::new();
        let probe = |id, wire_form_v1| Frame::ProbeEnv {
            id,
            working_dir: Some(root.path().to_owned()),
            health_only: false,
            wire_form_v1,
        };
        Wire::Json.encode(&probe(1, offered), &mut bytes)?;
        peer.write_all(&bytes).await?;
        assert!(
            matches!(Wire::Json.read(&mut peer).await?, Some(Frame::EnvInfo { id: 1, wire_form_v1_ack, .. }) if wire_form_v1_ack == offered)
        );
        let negotiated = Wire::negotiated(offered);
        if !offered {
            // A delayed probe is just an ordinary RPC. It cannot switch modes.
            Wire::Json.encode(&probe(2, true), &mut bytes)?;
            peer.write_all(&bytes).await?;
            assert!(matches!(
                Wire::Json.read(&mut peer).await?,
                Some(Frame::EnvInfo {
                    id: 2,
                    wire_form_v1_ack: false,
                    ..
                })
            ));
        }
        negotiated.encode(&Frame::EnvPing { id: 3 }, &mut bytes)?;
        peer.write_all(&bytes).await?;
        assert!(matches!(
            negotiated.read(&mut peer).await?,
            Some(Frame::EnvPong { id: 3 })
        ));
        negotiated.encode(&Frame::EnvPing { id: 1 }, &mut bytes)?;
        peer.write_all(&bytes).await?;
        assert!(
            timeout(Duration::from_secs(5), task)
                .await??
                .unwrap_err()
                .to_string()
                .contains("duplicate")
        );
    }
    Ok(())
}

mod traffic;
