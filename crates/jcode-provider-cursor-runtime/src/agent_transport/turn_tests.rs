use super::*;
use crate::{ToolResultMultiplexer, wire};
use jcode_provider_core::NativeToolResult;
use tokio::time::timeout;

const AUTH: &[u8] = br#"{"error":{"code":"unauthenticated"}}"#;

fn trailer(payload: &[u8]) -> Vec<u8> {
    let mut frame = connect_frame(payload);
    frame[0] |= 2;
    frame
}

fn text(value: &str) -> Vec<u8> {
    connect_frame(&field_ld(1, &field_ld(1, &field_str(1, value))))
}

fn call(id: u64, exec: &str, call: &str) -> Vec<u8> {
    let mut args = field_str(1, "cc_example");
    args.extend(field_str(3, call));
    let mut msg = field_varint(1, id);
    msg.extend(field_str(15, exec));
    msg.extend(field_ld(11, &args));
    connect_frame(&field_ld(2, &msg))
}

/// Exercise the real response loop and route lifetime over local HTTP/2.
struct Exchange {
    server: h2::SendStream<Bytes>,
    replies: h2::RecvStream,
    events: mpsc::Receiver<Result<StreamEvent>>,
    callbacks: ToolResultMultiplexer,
    tasks: tokio::task::JoinSet<()>,
}

impl Exchange {
    async fn open(status: u16) -> Self {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let mut tasks = tokio::task::JoinSet::new();
        let (ready, wait) = tokio::sync::oneshot::channel();
        tasks.spawn(async move {
            let mut server = h2::server::handshake(server_io).await.unwrap();
            let (request, mut respond) = server.accept().await.unwrap().unwrap();
            let response = http::Response::builder().status(status).body(()).unwrap();
            let send = respond.send_response(response, false).unwrap();
            ready.send((request.into_body(), send)).unwrap();
            while server.accept().await.is_some() {}
        });
        let (mut client, connection) = h2::client::handshake(client_io).await.unwrap();
        tasks.spawn(async move {
            let _ = connection.await;
        });
        let request = http::Request::post("https://cursor.test/run")
            .body(())
            .unwrap();
        let (response, stream) = client.send_request(request, false).unwrap();
        let (replies, server) = wait.await.unwrap();
        let response = response.await.unwrap();
        let (tx, events) = mpsc::channel(16);
        let (results, mut rx) = mpsc::channel(16);
        let callbacks = ToolResultMultiplexer::new();
        let guard = callbacks.register("stream", results);
        tasks.spawn(async move {
            let run = read_response(response, stream, "stream", &[], &mut rx, &tx);
            crate::forward_turn(tx.clone(), guard, run).await;
        });
        Self {
            server,
            replies,
            events,
            callbacks,
            tasks,
        }
    }

    fn send(&mut self, frame: Vec<u8>) {
        self.server.send_data(Bytes::from(frame), false).unwrap();
    }

    async fn event(&mut self) -> Result<StreamEvent> {
        timeout(Duration::from_secs(1), self.events.recv())
            .await
            .unwrap()
            .unwrap()
    }

    async fn failure(&mut self) -> anyhow::Error {
        let err = self.event().await.unwrap_err();
        assert!(self.events.recv().await.is_none(), "error must be terminal");
        err
    }

    async fn request_id(&mut self) -> String {
        let StreamEvent::NativeToolCall { request_id, .. } = self.event().await.unwrap() else {
            panic!("missing native call");
        };
        request_id
    }

    async fn reply(&mut self, receipt: NativeToolResult) -> Vec<u8> {
        self.callbacks.dispatch(receipt).unwrap();
        let data = timeout(Duration::from_secs(1), self.replies.data())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let (_, frame, consumed) = next_frame(&data).unwrap().unwrap();
        assert_eq!(consumed, data.len());
        let exec = wire::iter_fields(&frame).find(|f| f.field == 2).unwrap();
        exec.data.to_vec()
    }
}

#[tokio::test]
async fn only_explicit_pre_acceptance_auth_rejections_allow_refresh() {
    for (status, refresh) in [(401, true), (403, false), (503, false)] {
        let mut exchange = Exchange::open(status).await;
        assert_eq!(exchange.failure().await.is::<PreAcceptanceAuth>(), refresh);
    }
    for auth in [
        AUTH,
        br#"{"error":{"message":"ERROR_NOT_LOGGED_IN"}}"#,
        br#"{"error":{"actionRequired":"login"}}"#,
    ] {
        let mut exchange = Exchange::open(200).await;
        exchange.send(trailer(auth));
        assert!(exchange.failure().await.is::<PreAcceptanceAuth>());
    }

    let mut exchange = Exchange::open(200).await;
    exchange.send([text("partial"), trailer(AUTH)].concat());
    assert!(matches!(
        exchange.event().await.unwrap(),
        StreamEvent::TextDelta(_)
    ));
    assert!(!exchange.failure().await.is::<PreAcceptanceAuth>());
}

#[tokio::test]
async fn reasoning_closes_the_replay_fence_even_without_text() {
    let mut exchange = Exchange::open(200).await;
    let thinking = connect_frame(&field_ld(1, &field_ld(4, &field_str(1, "thinking"))));
    exchange.send([thinking, trailer(AUTH)].concat());
    assert!(matches!(
        exchange.event().await.unwrap(),
        StreamEvent::ThinkingStart
    ));
    assert!(matches!(
        exchange.event().await.unwrap(),
        StreamEvent::ThinkingDelta(_)
    ));
    assert!(matches!(
        exchange.event().await.unwrap(),
        StreamEvent::ThinkingEnd
    ));
    assert!(!exchange.failure().await.is::<PreAcceptanceAuth>());
}

#[test]
fn unencodable_schema_cannot_silently_drop_all_advertised_tools() {
    let mut schema = serde_json::Value::Null;
    for _ in 0..=wire::MAX_VALUE_DEPTH {
        schema = serde_json::Value::Array(vec![schema]);
    }
    let tool = jcode_message_types::ToolDefinition {
        name: "nested".into(),
        description: String::new(),
        input_schema: schema,
        defer_loading: false,
    };
    let error = build_run_frames(
        "prompt",
        &resolve_model_id("model", None),
        ".",
        &[tool],
        "req",
    )
    .unwrap_err();
    assert!(error.to_string().contains("advertise Cursor tools"));
}

#[tokio::test(start_paused = true)]
async fn expired_receipts_never_reach_the_wire() {
    let mut turn = turn::Turn::new();
    let id = turn
        .begin_call("stream", 7, String::new(), String::new())
        .unwrap();
    tokio::time::advance(Duration::from_secs(300)).await;
    let receipt = NativeToolResult::success(id, "late".into());
    assert!(
        turn.send_receipt(receipt, |_| panic!("late callback forwarded"))
            .is_err()
    );
    assert!(!turn.terminal(AUTH).unwrap_err().is::<PreAcceptanceAuth>());
}

#[tokio::test]
async fn tool_request_id_preserves_colons_and_receipt_cannot_reopen_auth_replay() {
    let mut exchange = Exchange::open(200).await;
    exchange.send(call(42, "call:step_1", "mcp-call"));
    let id = exchange.request_id().await;
    assert_eq!(id, "stream:42:call:step_1");
    let result = exchange
        .reply(NativeToolResult::success(id, "ok".into()))
        .await;
    assert!(wire::iter_fields(&result).any(|f| f.field == 1 && f.varint == 42));
    assert!(wire::iter_fields(&result).any(|f| f.field == 15 && f.data == b"call:step_1"));
    exchange.send(trailer(AUTH));
    assert!(!exchange.failure().await.is::<PreAcceptanceAuth>());
}

#[tokio::test]
async fn terminal_while_work_is_outstanding_is_not_success_or_replayable() {
    for payload in [b"{}".as_slice(), AUTH] {
        let mut exchange = Exchange::open(200).await;
        exchange.send([call(1, "exec", "tool"), trailer(payload)].concat());
        let id = exchange.request_id().await;
        let error = exchange.failure().await;
        assert!(!error.is::<PreAcceptanceAuth>());
        assert!(
            exchange
                .callbacks
                .dispatch(NativeToolResult::success(id, "late".into()))
                .is_err()
        );
    }
}

#[tokio::test]
async fn duplicate_native_ids_are_never_redispatched_even_after_a_result() {
    for duplicate in [
        call(1, "exec", "tool"),
        call(1, "new", "new"),
        call(2, "exec", "new"),
        call(2, "new", "tool"),
    ] {
        let mut exchange = Exchange::open(200).await;
        exchange.send(call(1, "exec", "tool"));
        let id = exchange.request_id().await;
        exchange
            .reply(NativeToolResult::success(id, String::new()))
            .await;
        exchange.send(duplicate);
        assert!(exchange.failure().await.to_string().contains("Duplicate"));
    }
}

#[tokio::test]
async fn receipts_can_arrive_out_of_order_but_only_once() {
    for duplicate in [true, false] {
        let mut exchange = Exchange::open(200).await;
        exchange.send([call(1, "a", "one"), call(2, "b", "two")].concat());
        let first = exchange.request_id().await;
        let second = exchange.request_id().await;
        let receipt = NativeToolResult::error(second, "failed".into());
        let result = exchange.reply(receipt.clone()).await;
        assert!(wire::iter_fields(&result).any(|f| f.field == 1 && f.varint == 2));
        if duplicate {
            exchange.callbacks.dispatch(receipt).unwrap();
            assert!(exchange.failure().await.to_string().contains("duplicate"));
        } else {
            let result = exchange
                .reply(NativeToolResult::success(first, "ok".into()))
                .await;
            assert!(wire::iter_fields(&result).any(|f| f.field == 1 && f.varint == 1));
            exchange.send([text("done"), trailer(b"{}")].concat());
            assert!(matches!(
                exchange.event().await.unwrap(),
                StreamEvent::TextDelta(_)
            ));
            assert!(matches!(
                exchange.event().await.unwrap(),
                StreamEvent::MessageEnd { .. }
            ));
            assert!(exchange.events.recv().await.is_none());
        }
    }
}

#[test]
fn a_malformed_or_failed_receipt_does_not_settle_work() {
    let mut turn = turn::Turn::new();
    let id = turn
        .begin_call("stream", 1, "exec".into(), "tool".into())
        .unwrap();
    let valid = NativeToolResult::success(id, "ok".into());
    let mut missing = valid.clone();
    missing.result.output = None;
    let mut conflicting = valid.clone();
    conflicting.result.error = Some("error".into());
    let mut wrong_kind = valid.clone();
    wrong_kind.is_error = true;
    let mut wrong_type = valid.clone();
    wrong_type.msg_type = "not_a_receipt";
    for receipt in [
        missing,
        conflicting,
        wrong_kind,
        wrong_type,
        NativeToolResult::error("stream:not-an-id:exec".into(), "wrong id".into()),
        NativeToolResult::error("other:1:exec".into(), "wrong route".into()),
    ] {
        assert!(
            turn.send_receipt(receipt, |_| panic!("invalid receipt forwarded"))
                .is_err()
        );
    }
    let error = turn
        .send_receipt(valid, |_| anyhow::bail!("write failed"))
        .unwrap_err();
    assert!(format!("{error:#}").contains("write failed"));
    assert!(turn.terminal(b"{}").is_err());
}

#[tokio::test]
async fn either_cursor_correlation_key_is_sufficient_on_its_own() {
    let mut exchange = Exchange::open(200).await;
    for (identity, expected) in [
        (field_varint(1, 7), "stream:7:"),
        (field_str(15, "new:key"), "stream:0:new:key"),
    ] {
        let message = [identity, field_ld(11, &field_str(1, "cc_example"))].concat();
        exchange.send(connect_frame(&field_ld(2, &message)));
        let id = exchange.request_id().await;
        assert_eq!(id, expected);
        exchange
            .reply(NativeToolResult::success(id, "ok".into()))
            .await;
    }
    exchange.send(trailer(b"{}"));
    assert!(matches!(
        exchange.event().await.unwrap(),
        StreamEvent::MessageEnd { .. }
    ));
}

#[tokio::test]
async fn invalid_native_call_frames_fail_before_dispatch() {
    let mut duplicate_id = field_varint(1, 1);
    duplicate_id.extend(field_varint(1, 2));
    duplicate_id.extend(field_ld(11, &field_str(1, "cc_example")));
    let mut truncated = field_varint(1, 1);
    truncated.extend(field_ld(11, &field_str(1, "cc_example")));
    truncated.push(0x80);
    for frame in [
        call(0, "", "tool"),
        call(0, "  ", "tool"),
        call(u64::from(u32::MAX) + 1, "exec", "tool"),
        connect_frame(&field_ld(2, &duplicate_id)),
        connect_frame(&field_ld(2, &truncated)),
        connect_frame(&field_ld(2, &[])),
        connect_frame(&field_ld(2, &field_ld(77, &[]))),
    ] {
        let mut exchange = Exchange::open(200).await;
        exchange.send([frame, trailer(b"{}")].concat());
        assert!(!exchange.failure().await.is::<PreAcceptanceAuth>());
    }
}

#[tokio::test]
async fn incomplete_nested_arguments_never_reach_a_native_callback() {
    let entry = |value: &[u8]| [field_str(1, "option"), field_ld(2, value)].concat();
    let valid = entry(&field_str(3, "value"));
    let invalid_child = field_ld(1, &entry(&[0x1a, 2, b'x']));
    for malformed in [
        [valid.clone(), field_str(1, "other")].concat(),
        [valid.clone(), field_ld(2, &field_str(3, "replacement"))].concat(),
        entry(&[0xff]),
        entry(&field_ld(5, &invalid_child)),
        entry(&field_ld(6, &field_ld(1, &[0x1a, 2, b'x']))),
        entry(&[field_str(3, "ok"), vec![0x80]].concat()),
        entry(&wire::field_fixed64(2, f64::NAN)),
        entry(&[field_str(3, "one"), field_str(3, "two")].concat()),
    ] {
        let args = [field_str(1, "cc_example"), field_ld(2, &malformed)].concat();
        let message = [field_varint(1, 7), field_ld(11, &args)].concat();
        let mut exchange = Exchange::open(200).await;
        exchange.send([connect_frame(&field_ld(2, &message)), trailer(b"{}")].concat());
        assert!(!exchange.failure().await.is::<PreAcceptanceAuth>());
    }
    for (value, expected) in [
        (b"text".as_slice(), serde_json::json!("text")),
        (br#"{"n":3}"#, serde_json::json!({"n":3})),
        (b"2", serde_json::json!(2)),
    ] {
        let decoded = wire::decode_cursor_args_map(&field_ld(2, &entry(value))).unwrap();
        assert_eq!(decoded["option"], expected);
    }
}

#[tokio::test]
async fn only_one_well_formed_success_trailer_can_finish_the_turn() {
    let mut reserved = trailer(b"{}");
    reserved[0] |= 4;
    for frame in [
        trailer(b"not-json"),
        trailer(b"null"),
        trailer(br#"{"code":"internal","message":"failed"}"#),
        trailer(br#"{"error":{"code":"internal"}}"#),
        [trailer(b"{}"), trailer(AUTH)].concat(),
        reserved,
    ] {
        let mut exchange = Exchange::open(200).await;
        exchange.send(frame);
        assert!(!exchange.failure().await.is::<PreAcceptanceAuth>());
    }
    let mut exchange = Exchange::open(200).await;
    exchange
        .server
        .send_data(Bytes::from(text("partial")), true)
        .unwrap();
    assert!(matches!(
        exchange.event().await.unwrap(),
        StreamEvent::TextDelta(_)
    ));
    assert!(
        exchange
            .failure()
            .await
            .to_string()
            .contains("terminal frame")
    );
}

#[tokio::test(start_paused = true)]
async fn text_idle_is_not_a_success_trailer() {
    let mut exchange = Exchange::open(200).await;
    exchange.send(text("partial"));
    assert!(matches!(
        exchange.event().await.unwrap(),
        StreamEvent::TextDelta(_)
    ));
    tokio::time::advance(Duration::from_secs(31)).await;
    assert!(exchange.failure().await.to_string().contains("timed out"));
}

#[tokio::test(start_paused = true)]
async fn missing_receipt_has_its_own_deadline_even_with_other_activity() {
    let mut exchange = Exchange::open(200).await;
    exchange.send(call(1, "exec", "tool"));
    let id = exchange.request_id().await;
    tokio::time::advance(Duration::from_secs(290)).await;
    exchange.send([text("progress"), call(2, "other", "other")].concat());
    assert!(matches!(
        exchange.event().await.unwrap(),
        StreamEvent::TextDelta(_)
    ));
    let _other = exchange.request_id().await;
    tokio::time::advance(Duration::from_secs(11)).await;
    assert!(
        exchange
            .failure()
            .await
            .to_string()
            .contains("native tool results")
    );
    assert!(
        exchange
            .callbacks
            .dispatch(NativeToolResult::success(id, "late".into()))
            .is_err()
    );
}

#[tokio::test]
async fn consumer_drop_cancels_an_idle_turn_and_removes_the_result_route() {
    let mut exchange = Exchange::open(200).await;
    exchange.send(call(1, "exec", "tool"));
    let id = exchange.request_id().await;
    drop(exchange.events);
    timeout(Duration::from_secs(1), exchange.tasks.join_next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        exchange
            .callbacks
            .dispatch(NativeToolResult::success(id, "late".into()))
            .is_err()
    );
    assert!(exchange.callbacks.routes.lock().unwrap().is_empty());
}

#[tokio::test]
async fn closed_callback_route_errors_immediately_while_a_tool_is_pending() {
    let mut exchange = Exchange::open(200).await;
    exchange.send(call(1, "exec", "tool"));
    let _id = exchange.request_id().await;
    exchange.callbacks.routes.lock().unwrap().clear();
    assert!(
        exchange
            .failure()
            .await
            .to_string()
            .contains("route closed")
    );
}

#[test]
fn an_overloaded_route_fails_closed_without_blocking_other_streams() {
    let mux = ToolResultMultiplexer::new();
    let (slow, mut slow_rx) = mpsc::channel(1);
    let (fast, mut fast_rx) = mpsc::channel(1);
    let _slow = mux.register("slow", slow);
    let _fast = mux.register("fast", fast);
    let receipt = |id: &str| NativeToolResult::success(id.into(), "done".into());
    mux.dispatch(receipt("slow:1:first")).unwrap();
    assert!(mux.dispatch(receipt("slow:2:second")).is_err());
    assert!(slow_rx.is_closed());
    assert_eq!(slow_rx.try_recv().unwrap().request_id, "slow:1:first");
    mux.dispatch(receipt("fast:3:third")).unwrap();
    assert_eq!(fast_rx.try_recv().unwrap().request_id, "fast:3:third");
}
