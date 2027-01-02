use super::*;
use crate::message::StreamEvent as S;
use crate::serverless_client::read_turn_events;
use futures::io::Cursor;
use jcode_serverless::gateway::LiveTurnEvent as L;
use serde_json::json;

const END: &str = "data: {\"type\":\"end\",\"status\":\"200 OK\",\"body\":\"done\"}\n\n";

#[tokio::test]
async fn runtime_notices_are_ordered_display_only_and_reset_at_handoff() {
    let current = json!({"revision":"abcdef123","semver":"1.0.1","protocol":2,"min_protocol":1,"checkpoint":1});
    let target = json!({"revision":"d12345678","semver":"1.0.2","protocol":3,"min_protocol":3,"checkpoint":1});
    let event = |seq, stage| json!({"type":"progress","seq":seq,"runtime":{"current":current,"target":target,"stage":stage}});
    let wire = format!(
        "data: {}\n\ndata: {}\n\ndata: {}\n\n{END}",
        event(5, "client_update"),
        event(4, "waiting"),
        event(1, "unknown_outcome")
    );
    let (tx, mut rx) = progress_channel();
    let mut observed = false;
    let mut offset = ProgressOffset::default();
    read_turn_events(
        Cursor::new(wire),
        Some(&tx),
        &mut observed,
        &mut offset,
        async {},
        false,
        jcode_form_wire::Format::Sse,
    )
    .await
    .unwrap();
    assert!(!observed);
    assert!(offset.request_header().is_none());
    let mut relay = LiveRelay::default();
    let first = relay.progress(rx.recv().await.unwrap(), "s");
    assert!(
        matches!(first.as_slice(), [S::StatusDetail { detail }] if detail.contains("abcdef123") && detail.contains("d12345678") && detail.contains("v3+") && detail.contains("rebuild"))
    );
    assert!(relay.progress(rx.recv().await.unwrap(), "s").is_empty());
    relay.progress(Progress::Handoff, "s");
    assert!(
        matches!(relay.progress(rx.recv().await.unwrap(), "s").as_slice(),[S::StatusDetail { detail }] if detail.contains("no replay"))
    );
    assert!(!relay.shown_any);
}

#[test]
fn interleave_relay_preserves_roles_and_accepts_legacy_snapshots() {
    let mut relay = LiveRelay::default();
    let events = serde_json::from_value(json!([
        {"kind":"interleaved", "content":"same", "display_role":"background_task"},
        {"kind":"interleaved", "content":"same", "display_role":"user", "client_ids":["a"]},
        {"kind":"interleaved", "content":"same"}
    ]))
    .unwrap();
    let snapshot = LiveTurnProgress {
        events,
        ..Default::default()
    };
    let received = relay.progress(Progress::Snapshot(snapshot.clone()), "s");
    let roles = received
        .iter()
        .map(|event| {
            let S::SoftInterruptRelayed {
                content,
                display_role,
                client_ids,
                local_attachments,
            } = event
            else {
                panic!("not an interleave")
            };
            assert_eq!(content, "same");
            assert!(local_attachments.0.is_empty());
            (
                display_role.as_deref(),
                client_ids.first().map(String::as_str),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        roles,
        [
            (Some("background_task"), None),
            (Some("user"), Some("a")),
            (None, None)
        ]
    );
    assert!(relay.progress(Progress::Snapshot(snapshot), "s").is_empty());
}

#[tokio::test]
async fn live_account_poll_cannot_be_rolled_back_by_buffered_sse() {
    let mut relay = LiveRelay::default();
    let poll = Progress::Snapshot(LiveTurnProgress {
        served_account: Some("openai-api".into()),
        served_model: Some("gpt-current".into()),
        seq: 5,
        ..Default::default()
    });
    assert!(matches!(relay.progress(poll, "s").as_slice(),
        [S::ServingAccount { account_key }, S::ResolvedModel { model }]
            if account_key == "openai-api" && model == "gpt-current"));
    let wire = format!(
        "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: {}\n\n{END}",
        json!({"type":"progress", "served_account":"openai:work", "served_model":"gpt-old", "seq":2}),
        json!({"type":"progress", "served_model":"gpt-stale", "seq":5}),
        json!({"type":"progress", "served_account":"openai:home", "served_model":"gpt-next", "seq":6}),
        json!({"type":"progress", "served_model":"gpt-final", "seq":8}),
    );
    let (tx, mut rx) = progress_channel();
    let mut observed = false;
    read_turn_events(
        Cursor::new(wire),
        Some(&tx),
        &mut observed,
        &mut ProgressOffset::default(),
        async {},
        false,
        jcode_form_wire::Format::Sse,
    )
    .await
    .unwrap();
    assert!(!observed, "identity alone is not replayable content");
    assert!(relay.progress(rx.recv().await.unwrap(), "s").is_empty());
    assert!(relay.progress(rx.recv().await.unwrap(), "s").is_empty());
    assert!(
        matches!(relay.progress(rx.recv().await.unwrap(), "s").as_slice(),
        [S::ServingAccount { account_key }, S::ResolvedModel { model }]
            if account_key == "openai:home" && model == "gpt-next")
    );
    assert!(
        matches!(relay.progress(rx.recv().await.unwrap(), "s").as_slice(),
        [S::ResolvedModel { model }] if model == "gpt-final")
    );
    let pending = Progress::Snapshot(LiveTurnProgress {
        served_account: Some("openai:stale".into()),
        seq: 7,
        ..Default::default()
    });
    assert!(relay.progress(pending, "s").is_empty());
    for (seq, served_model) in [(10, None), (9, Some("gpt-stale".into()))] {
        let snapshot = LiveTurnProgress {
            seq,
            served_model,
            ..Default::default()
        };
        assert!(relay.progress(Progress::Snapshot(snapshot), "s").is_empty());
    }
    assert!(!relay.shown_any);
}

#[tokio::test]
async fn long_sse_stream_queues_only_new_payload_and_backpressures_the_reader() {
    const N: usize = 2048;
    const OUTPUT: usize = 64 * 1024;
    let first = json!({"type":"progress", "events":[
        {"kind":"tool_done", "id":"old", "output":"x".repeat(OUTPUT)},
        {"kind":"tool_start", "id":"next", "name":"write"}
    ]});
    let mut wire = format!("data: {first}\n\n");
    for n in 0..N {
        let update = json!({"type":"progress", "text":"x", "events":[
            {"kind":"tool_input", "id":"next", "delta":n.to_string()}
        ]});
        wire.push_str(&format!("data: {update}\n\n"));
    }
    wire.push_str(END);
    let (tx, mut rx) = progress_channel();
    let read = async move {
        let mut observed = false;
        let (_, body) = read_turn_events(
            Cursor::new(wire),
            Some(&tx),
            &mut observed,
            &mut ProgressOffset::default(),
            async {},
            false,
            jcode_form_wire::Format::Sse,
        )
        .await
        .unwrap();
        assert!(observed);
        assert_eq!(body, "done");
    };
    tokio::pin!(read);
    // The whole input is immediately readable. A stalled consumer must stop
    // the producer at the queue bound, well before it reaches the terminal frame.
    assert!(futures::poll!(&mut read).is_pending());
    assert_eq!(rx.len(), rx.max_capacity());
    assert!(rx.len() < N);
    let drain = async {
        let mut relay = LiveRelay::default();
        let (mut events, mut text, mut output, mut inputs) = (0, 0, 0, 0);
        while let Some(progress) = rx.recv().await {
            let Progress::Delta { frame, .. } = &progress else {
                panic!("SSE must not enqueue cumulative snapshots");
            };
            events += frame.events.len();
            text += frame.text.len();
            for event in relay.progress(progress, "test") {
                match event {
                    S::ToolResult { content, .. } => output += content.len(),
                    S::ToolUseStart { id, .. } => assert_eq!(id, "next"),
                    S::ToolInputDeltaFor { id, delta } => {
                        assert_eq!(id, "next");
                        assert_eq!(delta, inputs.to_string());
                        inputs += 1;
                    }
                    _ => panic!("unexpected rendered event"),
                }
            }
        }
        // A large early result appears once, not once per subsequent frame.
        assert_eq!((events, text, output, inputs), (N + 2, N, OUTPUT, N));
    };
    tokio::join!(read, drain);
}

#[test]
fn poll_sse_and_receipt_overlap_emit_each_tool_fragment_once_until_handoff() {
    let events = [
        L::ToolStart {
            id: "a".into(),
            name: "write".into(),
        },
        L::ToolInput {
            id: Some("a".into()),
            delta: "{".into(),
        },
        L::ToolInput {
            id: Some("a".into()),
            delta: "\"path\":".into(),
        },
        L::ToolInput {
            id: None,
            delta: "\"x\"}".into(),
        },
        L::ToolExec { id: "a".into() },
    ];
    let frame = |range: std::ops::Range<usize>| LiveTurnProgress {
        events: events[range].to_vec(),
        ..Default::default()
    };
    let mut relay = LiveRelay::default();
    let mut offset = ProgressOffset::default();
    let mut render = |p| relay.progress(p, "test");
    assert!(matches!(&render(Progress::Snapshot(frame(0..2)))[..],
        [S::ToolUseStart { .. }, S::ToolInputDeltaFor { id, delta }] if id == "a" && delta == "{"));
    assert!(render(offset.delta(frame(0..1), false)).is_empty());
    assert!(matches!(&render(offset.delta(frame(1..3), false))[..],
        [S::ToolInputDeltaFor { id, delta }] if id == "a" && delta == "\"path\":"));
    assert!(matches!(&render(offset.delta(frame(3..4), false))[..],
        [S::ToolInputDelta(delta)] if delta == "\"x\"}"));
    render(Progress::Connection(
        crate::message::ConnectionPhase::Connecting,
        "recovering",
    ));
    assert!(matches!(&render(Progress::Snapshot(frame(0..5)))[..],
        [S::ToolUseEndFor { id }] if id == "a"));
    assert!(render(Progress::Snapshot(frame(0..5))).is_empty());
    assert!(render(Progress::Handoff).is_empty());
    assert!(
        matches!(&render(ProgressOffset::default().delta(frame(0..1), false))[..],
        [S::ToolUseStart { id, .. }] if id == "a")
    );
}

#[tokio::test]
async fn interrupted_frames_preserve_separate_wire_and_render_positions() {
    let (tx, mut rx) = progress_channel();
    let mut offset = ProgressOffset::default();
    let mut observed = false;
    let wire = format!(
        "data: {}\n\ndata: {}\n",
        json!({"type":"progress", "text":"π", "events":[
        {"kind":"future_display_event"}, {"kind":"text","text":"π"}]}),
        json!({"type":"progress", "text":"not delivered"})
    );
    read_turn_events(
        Cursor::new(wire),
        Some(&tx),
        &mut observed,
        &mut offset,
        async {},
        true,
        jcode_form_wire::Format::Sse,
    )
    .await
    .unwrap_err();
    assert!(observed);
    assert_eq!(offset.request_header().as_deref(), Some("2:2"));
    let mut relay = LiveRelay::default();
    let mut render = |p| relay.progress(p, "test");
    assert!(matches!(&render(rx.try_recv().unwrap())[..], [S::TextDelta(text)] if text == "π"));
    assert!(rx.try_recv().is_err());
    let tool = L::ToolExec { id: "x".into() };
    let suffix = LiveTurnProgress {
        events: vec![tool.clone()],
        ..Default::default()
    };
    assert!(matches!(&render(offset.delta(suffix,true))[..], [S::ToolUseEndFor {id}] if id=="x"));
    assert_eq!(offset.request_header().as_deref(), Some("3:2"));
    // If an old owner returns a complete prefix the positions are replaced,
    // not added. Tool events that were already rendered do not appear twice.
    let full = LiveTurnProgress {
        text: "π!".into(),
        events: vec![
            L::Text { text: "π".into() },
            tool,
            L::Text { text: "!".into() },
        ],
        ..Default::default()
    };
    assert!(matches!(&render(offset.snapshot(full))[..], [S::TextDelta(text)] if text=="!"));
    assert_eq!(offset.request_header().as_deref(), Some("3:3"));
}

#[tokio::test]
async fn legacy_text_overlap_and_sparse_frame_state_survive_sse_and_receipt() {
    let mut relay = LiveRelay::default();
    let snapshot = |text: &str| {
        Progress::Snapshot(LiveTurnProgress {
            text: text.into(),
            ..Default::default()
        })
    };
    let mut out = relay.progress(snapshot("aé"), "test");
    let wire = concat!(
        "data: {\"type\":\"progress\",\"text\":\"a\",\"input_tokens\":42,\"worker_live\":{\"w\":{}}}\n\n",
        "data: {\"type\":\"progress\",\"text\":\"é!\",\"output_tokens\":7}\n\n",
        "data: {\"type\":\"progress\",\"worker_live\":{}}\n\n",
    ).to_owned() + END;
    let (tx, mut rx) = progress_channel();
    let mut observed = false;
    read_turn_events(
        Cursor::new(wire),
        Some(&tx),
        &mut observed,
        &mut ProgressOffset::default(),
        async {},
        false,
        jcode_form_wire::Format::Sse,
    )
    .await
    .unwrap();
    for i in 0..3 {
        out.extend(relay.progress(rx.try_recv().unwrap(), "test"));
        assert_eq!(relay.worker_live.contains_key("w"), i < 2);
    }
    out.extend(relay.progress(snapshot("aé!z"), "test"));
    assert!(matches!(&out[..], [
        S::TextDelta(a), S::TextDelta(b), S::TextDelta(c)
    ] if a == "aé" && b == "!" && c == "z"));
    assert_eq!(relay.final_rest("aé!z.".into()), ".");
}

#[tokio::test]
async fn form_frames_count_only_delivered_events_and_preserve_both_offsets() {
    use jcode_form_wire::{self as wire, Format, Tag};
    let mut frames = vec![];
    wire::append(&mut frames, Tag::Heartbeat, b"").unwrap();
    wire::append(&mut frames, Tag::Text, "π".as_bytes()).unwrap();
    wire::append(&mut frames, Tag::Reasoning, b"private").unwrap();
    wire::append(&mut frames, Tag::TextEvent, b"!").unwrap();
    wire::append(
        &mut frames,
        Tag::Progress,
        br#"{"type":"progress","events":[{"kind":"future_action"}],"vault_sync_requested":true}"#,
    )
    .unwrap();
    let delivered = frames.len();
    wire::append(&mut frames, Tag::Text, b"incomplete").unwrap();
    for n in delivered..frames.len() {
        let (tx, mut rx) = progress_channel();
        let mut observed = false;
        let mut offset = ProgressOffset::default();
        let mut sync = false;
        let error = read_turn_events(
            Cursor::new(&frames[..n]),
            Some(&tx),
            &mut observed,
            &mut offset,
            async {
                sync = true;
            },
            true,
            Format::Form,
        )
        .await
        .unwrap_err();
        assert!(error.is::<std::io::Error>());
        assert!(observed && sync);
        assert_eq!(offset.request_header().as_deref(), Some("4:2"));
        let mut relay = LiveRelay::default();
        let mut rendered = String::new();
        while let Ok(delta) = rx.try_recv() {
            for event in relay.progress(delta, "session") {
                if let S::TextDelta(text) = event {
                    rendered.push_str(&text);
                }
            }
        }
        assert_eq!(rendered, "π!");
    }
}
