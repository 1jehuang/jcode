use super::*;
use crate::message::StreamEvent;
use crate::provider::{EventStream, NativeToolResult, Provider};
use futures::{StreamExt, TryStreamExt};
use tokio::io::{DuplexStream, duplex, split};
use tokio::time::{Duration, timeout};

mod inference_repair;
mod liveness;

type Peer = BufReader<DuplexStream>;
const LIMIT: Duration = Duration::from_secs(5);

#[tokio::test]
async fn negotiated_device_revocation_never_flushes_a_queued_call() -> Result<()> {
    for wire in [Wire::Json, Wire::FormV1] {
        for jobs in [false, true] {
            let (client, peer) = duplex(8192);
            let (r, w) = split(client);
            let (client, closed) = spawn_client_io(BufReader::new(r), w, None, None, None, wire);
            if jobs {
                client.enable_device_revoke();
            }
            let mut request = client.submit(hook(42))?;
            client.revoke();
            let mut peer = BufReader::new(peer);
            if jobs {
                assert!(matches!(
                    timeout(LIMIT, wire.read(&mut peer)).await??,
                    Some(Frame::DeviceRevoke)
                ));
            }
            assert!(timeout(LIMIT, wire.read(&mut peer)).await??.is_none());
            assert!(request.recv(LIMIT).await.is_err());
            let _ = timeout(LIMIT, closed).await?;
        }
    }
    Ok(())
}

async fn attach(session: &str) -> (Arc<Client>, Peer) {
    let (client, peer) = duplex(8192);
    let (r, w) = split(client);
    let _closed =
        attach_named_session_worker_stream(session, None, Some("submitter".into()), r, w, None)
            .await;
    (client_for(session).await.unwrap().0, BufReader::new(peer))
}
async fn read(peer: &mut Peer) -> Frame {
    timeout(LIMIT, transport::read_frame(peer))
        .await
        .unwrap()
        .unwrap()
        .unwrap()
}
async fn send(peer: &mut Peer, frame: Frame) {
    let mut line = serde_json::to_vec(&frame).unwrap();
    line.push(b'\n');
    peer.get_mut().write_all(&line).await.unwrap();
}
fn hook(id: u64) -> Frame {
    Frame::RunHook {
        id,
        command: "true".into(),
        stdin_json: "{}".into(),
        working_dir: None,
        timeout_ms: 100,
    }
}
fn hook_result(id: u64) -> Frame {
    Frame::HookResult {
        id,
        outcome: RemoteHookOutcome {
            exit_code: 0,
            stdout: "ok".into(),
            stderr: String::new(),
            timed_out: false,
        },
    }
}

fn bash_call(session: &str, id: u64) -> Frame {
    Frame::Call {
        id,
        name: "bash".into(),
        bash_terminal_v1: None,
        outer_handoff: false,
        input: serde_json::json!({"command":"not executed", "timeout":600000}),
        session_id: session.into(),
        message_id: "m".into(),
        tool_call_id: "t".into(),
        working_dir: None,
    }
}

#[tokio::test]
async fn bash_receipt_can_use_both_writes_without_following_a_replacement() -> Result<()> {
    let session = "transport::bash-receipt";
    let (client, mut original) = attach(session).await;
    let late = client.submit(bash_call(session, 1))?;
    let lost = client.submit(bash_call(session, 2))?;
    for expected in [1, 2] {
        assert!(matches!(read(&mut original).await, Frame::Call { id, .. } if id == expected));
    }
    let (_, mut replacement) = attach(session).await;
    tokio::time::pause();
    let start = tokio::time::Instant::now();
    let (late, lost, ()) = tokio::join!(
        receive_call(late, session),
        receive_call(lost, session),
        async {
            tokio::time::sleep(Duration::from_secs(659)).await;
            send(
                &mut original,
                Frame::Result {
                    id: 1,
                    output: "on original worker".into(),
                    metadata: None,
                    title: None,
                    error: None,
                    images: vec![],
                },
            )
            .await;
        }
    );
    assert!((675..677).contains(&start.elapsed().as_secs()));
    tokio::time::resume();
    assert_eq!(late?.output, "on original worker");
    let error = lost.unwrap_err();
    assert!(error.is::<UnknownToolOutcome>() && error.to_string().contains("deadline"));
    assert!(matches!(read(&mut original).await, Frame::Cancel { id: 2 }));
    assert_eq!(client.pending_count(), 0);
    unregister_session_worker(session).await;
    assert!(
        timeout(LIMIT, transport::read_frame(&mut replacement))
            .await??
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn bash_receipt_on_worker_timeout_cannot_complete_or_wake_the_gateway_task() -> Result<()> {
    let session = "transport::bash-promotion";
    let (client, mut peer) = attach(session).await;
    let request = client.submit(bash_call(session, 1))?;
    assert!(matches!(read(&mut peer).await, Frame::Call { id: 1, .. }));
    let dir = tempfile::tempdir()?;
    let manager = crate::background::BackgroundTaskManager::with_output_dir(dir.path().into());
    let task = manager
        .adopt_with_options(
            "bash",
            None,
            session,
            true,
            true,
            tokio::spawn(receive_call(request, session)),
        )
        .await;
    send(&mut peer, Frame::Result {
        id: 1, output: "private worker path".into(),
        metadata: Some(serde_json::json!({"background":true,"timeout_promoted":true,"task_id":"worker-only"})),
        title: None, error: None, images: vec![],
    }).await;
    let saved = manager
        .wait(&task.task_id, LIMIT, false)
        .await
        .unwrap()
        .task;
    assert!(saved.outcome_unknown() && saved.notify && !saved.wake);
    assert_eq!(saved.exit_code, None);
    assert!(!saved.error.unwrap().contains("private worker path"));
    unregister_session_worker(session).await;
    Ok(())
}

#[tokio::test]
async fn malformed_worker_wire_cannot_replay_or_complete_on_replacement() -> Result<()> {
    let session = "transport::binary-lost";
    let (local, peer) = duplex(8192);
    let (r, w) = split(local);
    let _closed = attach_gateway_worker_stream(
        session,
        None,
        Some("submitter".into()),
        r,
        w,
        None,
        jcode_serverless::gateway::WorkerCapabilities {
            form_v1: true,
            ..Default::default()
        },
    )
    .await;
    let (client, _) = client_for(session).await?;
    let request = client.submit(bash_call(session, 1))?;
    let mut original = BufReader::new(peer);
    assert!(matches!(
        timeout(LIMIT, Wire::FormV1.read(&mut original)).await??,
        Some(Frame::Call { id: 1, .. })
    ));
    let (_, mut replacement) = attach(session).await;
    // A valid JSON receipt on a binary socket is a protocol error, not an
    // invitation to downgrade and accept it or to retry the submitted call.
    original
        .write_all(b"{\"type\":\"result\",\"id\":1,\"output\":\"not valid\"}\n")
        .await?;
    let error = timeout(LIMIT, receive_call(request, session))
        .await?
        .unwrap_err();
    assert!(error.is::<UnknownToolOutcome>());
    assert!(!client.online());
    assert_eq!(client.pending_count(), 0);
    unregister_session_worker(session).await;
    assert!(
        timeout(LIMIT, transport::read_frame(&mut replacement))
            .await??
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn malformed_unknown_wrong_kind_and_truncated_frames_fail_all_waiters() {
    for bytes in [
        "not-json\n",
        "{\"type\":\"result\",\"id\":1}\n",
        "{\"type\":\"result\",\"output\":\"wrong kind\",\"id\":1}\n",
        "{\"type\":\"infer_end\",\"id\":111}\n",
        "{\"type\":\"probe_env\",\"id\":1}\n",
        "{\"type\":\"env_info\",\"id\":1,\"info\":{\"os\":\"linux\",\"arch\":\"test\"}}",
    ] {
        let (local, peer) = duplex(8192);
        let (r, w) = split(local);
        let (client, closed) = spawn_client_io(BufReader::new(r), w, None, None, None, Wire::Json);
        let mut peer = BufReader::new(peer);
        let mut probe = client
            .submit(Frame::ProbeEnv {
                id: 1,
                working_dir: None,
                health_only: false,
                wire_form_v1: false,
            })
            .unwrap();
        let mut second = client.submit(hook(2)).unwrap();
        assert!(matches!(
            read(&mut peer).await,
            Frame::ProbeEnv { id: 1, .. }
        ));
        assert!(matches!(
            read(&mut peer).await,
            Frame::RunHook { id: 2, .. }
        ));
        peer.get_mut().write_all(bytes.as_bytes()).await.unwrap();
        if !bytes.ends_with('\n') {
            peer.get_mut().shutdown().await.unwrap();
        }
        assert!(timeout(LIMIT, closed).await.unwrap().is_err());
        for request in [&mut probe, &mut second] {
            assert!(
                request
                    .recv(LIMIT)
                    .await
                    .err()
                    .unwrap()
                    .to_string()
                    .contains("disconnected")
            );
        }
        assert_eq!(client.pending_count(), 0);
        assert!(client.submit(hook(3)).is_err());
    }
}

#[tokio::test]
async fn hook_timeout_and_dropped_probe_cancel_only_their_own_requests() {
    let session = "transport::hook-timeout";
    let (client, mut peer) = attach(session).await;
    let hook = tokio::spawn(run_hook(session, "unused", "{}", None, 100));
    let Frame::RunHook { id, .. } = read(&mut peer).await else {
        panic!()
    };
    // Pool acquisition can wait for a different test's runtime. Only advance
    // virtual time once our RPC is on the wire, never across that shared lock.
    tokio::time::pause();
    let error = hook.await.unwrap().unwrap_err();
    tokio::time::resume();
    assert!(format!("{error:#}").contains("deadline"));
    assert_eq!(client.pending_count(), 0);
    assert!(matches!(read(&mut peer).await,Frame::Cancel {id:cancel} if id == cancel));
    let probe = tokio::spawn(probe_env(session, None));
    let Frame::ProbeEnv { id: probe_id, .. } = read(&mut peer).await else {
        panic!()
    };
    probe.abort();
    assert!(probe.await.unwrap_err().is_cancelled());
    assert!(matches!(read(&mut peer).await,Frame::Cancel {id} if id==probe_id));
    let last = tokio::spawn(run_hook(session, "unused", "{}", None, 100));
    let Frame::RunHook { id: last_id, .. } = read(&mut peer).await else {
        panic!()
    };
    send(&mut peer, hook_result(id)).await;
    send(&mut peer, hook_result(last_id)).await;
    assert_eq!(last.await.unwrap().unwrap().stdout, "ok");
    assert_eq!(client.pending_count(), 0);
    unregister_session_worker(session).await;
}

#[tokio::test(start_paused = true)]
async fn blocked_writer_is_not_an_infinite_rpc() {
    let (local, _peer) = duplex(8);
    let (r, w) = split(local);
    let (client, closed) = spawn_client_io(BufReader::new(r), w, None, None, None, Wire::Json);
    let mut request = client.submit(hook(1)).unwrap();
    assert!(
        timeout(Duration::from_secs(31), closed)
            .await
            .unwrap()
            .is_err()
    );
    assert!(request.recv(LIMIT).await.is_err());
    assert_eq!(client.pending_count(), 0);
}

#[tokio::test]
async fn broken_write_preserves_only_complete_same_socket_receipts() {
    use futures::FutureExt;
    use std::io::{ErrorKind, Result as IoResult};
    use std::pin::Pin;
    use std::task::{Context, Poll};

    // The first two requests have crossed the wire. Make their replies readable
    // *during* the third write, so this race is independent of select! ordering.
    // One large frame exhausts the old four-poll drain before either receipt.
    const DELTA_BYTES: usize = 5 * 1024 * 1024;
    struct PeerWriter(tokio::io::WriteHalf<DuplexStream>, u64);
    impl AsyncWrite for PeerWriter {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            bytes: &[u8],
        ) -> Poll<IoResult<usize>> {
            let frame: Frame = serde_json::from_slice(bytes).unwrap();
            self.1 += 1;
            assert_eq!(frame.request_id(), Some(self.1));
            if self.1 == 1 {
                self.0
                    .write_all(br#"{"type":"infer_event","id":1,"event":{"TextDelta":""#)
                    .now_or_never()
                    .unwrap()
                    .unwrap();
            }
            if self.1 < 3 {
                return Poll::Ready(Ok(bytes.len()));
            }
            let mut replies = vec![b'x'; DELTA_BYTES];
            replies.extend_from_slice(
                b"\"}}\n\
                  {\"type\":\"infer_event\",\"id\":1,\"event\":{\"MessageEnd\":{\"stop_reason\":null}}}\n\
                  {\"type\":\"infer_end\",\"id\":1}\n\
                  {\"type\":\"result\",\"id\":2,\"output\":\"done\"}\n\
                  {\"type\":\"result\",\"id\":3,\"output\":\"partial\"}",
            );
            self.0.write_all(&replies).now_or_never().unwrap().unwrap();
            Poll::Ready(Err(ErrorKind::BrokenPipe.into()))
        }
        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<IoResult<()>> {
            Poll::Ready(Ok(()))
        }
        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<IoResult<()>> {
            Poll::Ready(Ok(()))
        }
    }

    let session = "transport::receipt-race";
    let (reader, replies) = duplex(DELTA_BYTES + 1024);
    // Keep the input open after BrokenPipe. Do not wait for EOF or the
    // missing newline of the last (unconfirmed) reply.
    let (keep_open, replies) = split(replies);
    let closed = attach_named_session_worker_stream(
        session,
        None,
        Some("submitter".into()),
        reader,
        PeerWriter(replies, 0),
        None,
    )
    .await;
    let (client, _) = client_for(session).await.unwrap();
    let mut inference = client
        .submit(Frame::Infer {
            id: 1,
            binding: "bound".into(),
            messages: vec![],
            tools: vec![],
            system: String::new(),
            callback_v1: None,
        })
        .unwrap();
    let call = |id| {
        client
            .submit(Frame::Call {
                id,
                name: "write".into(),
                bash_terminal_v1: None,
                outer_handoff: false,
                input: Value::Null,
                session_id: session.into(),
                message_id: "m".into(),
                tool_call_id: "t".into(),
                working_dir: None,
            })
            .unwrap()
    };
    let completed = call(2);
    let (replacement, mut peer) = attach(session).await;
    let mut current = replacement.submit(hook(1)).unwrap();
    assert!(matches!(
        read(&mut peer).await,
        Frame::RunHook { id: 1, .. }
    ));
    let unknown = call(3);
    assert!(timeout(LIMIT, closed).await.unwrap().is_err());
    drop(keep_open);
    assert!(matches!(
        inference.recv(LIMIT).await.unwrap(),
        Frame::InferEvent { id: 1, event, .. }
            if matches!(*event, StreamEvent::TextDelta(ref text) if text.len() == DELTA_BYTES)
    ));
    assert!(matches!(
        inference.recv(LIMIT).await.unwrap(),
        Frame::InferEvent { id: 1, event, .. } if matches!(*event, StreamEvent::MessageEnd { .. })
    ));
    assert!(matches!(
        inference.recv(LIMIT).await.unwrap(),
        Frame::InferEnd { id: 1, error: None }
    ));
    assert_eq!(
        receive_call(completed, session).await.unwrap().output,
        "done"
    );
    assert!(
        receive_call(unknown, session)
            .await
            .unwrap_err()
            .is::<UnknownToolOutcome>()
    );
    assert_eq!(client.pending_count(), 0);
    assert!(client.submit(hook(4)).is_err());
    assert_eq!(replacement.pending_count(), 1);
    send(&mut peer, hook_result(1)).await;
    assert!(matches!(
        current.recv(LIMIT).await.unwrap(),
        Frame::HookResult { id: 1, .. }
    ));
    drop((current, replacement));
    unregister_session_worker(session).await;
    assert!(
        timeout(LIMIT, transport::read_frame(&mut peer))
            .await
            .unwrap()
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn completed_worker_request_id_cannot_be_reused_for_another_write() {
    let dir = tempfile::tempdir().unwrap();
    let (worker, peer) = duplex(8192);
    let (r, w) = split(worker);
    let task = tokio::spawn(run_worker_inner(r, w, false));
    let mut peer = BufReader::new(peer);
    let write = |content: &str| Frame::Call {
        id: 7,
        name: "write".into(),
        bash_terminal_v1: None,
        outer_handoff: false,
        input: serde_json::json!({"file_path":"marker","content":content}),
        session_id: "duplicate-wire".into(),
        message_id: "m".into(),
        tool_call_id: "t".into(),
        working_dir: Some(dir.path().to_owned()),
    };
    send(&mut peer, write("first")).await;
    assert!(matches!(
        read(&mut peer).await,
        Frame::Result {
            id: 7,
            error: None,
            ..
        }
    ));
    send(&mut peer, write("second")).await;
    let error = timeout(LIMIT, task).await.unwrap().unwrap().unwrap_err();
    assert!(error.to_string().contains("duplicate"));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("marker")).unwrap(),
        "first"
    );
}

#[tokio::test]
async fn worker_rejects_corrupt_or_wrong_direction_requests() {
    for bytes in [
        "invalid\n",
        "{\"type\":\"infer_end\",\"id\":1}\n",
        "{\"type\":\"infer_receipt\",\"id\":4,\"request_id\":\"no-call\",\"content\":\"x\",\"is_error\":false}\n",
    ] {
        let (worker, mut peer) = duplex(8192);
        let (r, w) = split(worker);
        let task = tokio::spawn(run_worker_inner(r, w, false));
        peer.write_all(bytes.as_bytes()).await.unwrap();
        assert!(timeout(LIMIT, task).await.unwrap().unwrap().is_err());
    }
}

fn callback(id: u64) -> Frame {
    Frame::InferCallback {
        id,
        request_id: "same-id".into(),
        tool_name: "read".into(),
        input: serde_json::json!({}),
    }
}

async fn open(session: &str, peer: &mut Peer, slot: &Callbacks) -> (u64, EventStream) {
    let stream = infer(session, "submitter", "binding", &[], &[], "", slot)
        .await
        .unwrap();
    let Frame::Infer {
        id,
        callback_v1: Some(_),
        ..
    } = read(peer).await
    else {
        panic!()
    };
    (id, stream)
}

#[tokio::test]
async fn silent_inference_expires_without_replaying_on_a_replacement_worker() {
    let session = "transport::silent-inference";
    let (client, mut original) = attach(session).await;
    let (id, mut stream) = open(session, &mut original, &Callbacks::default()).await;
    let (_, mut replacement) = attach(session).await;
    // Advance only the RPC deadline, never the shared dispatch pool lock.
    tokio::time::pause();
    let start = tokio::time::Instant::now();
    let error = timeout(inference::CALLBACK_LIMIT + LIMIT, stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(start.elapsed() >= inference::CALLBACK_LIMIT);
    tokio::time::resume();
    assert!(error.is::<tokio::time::error::Elapsed>());
    assert!(format!("{error:#}").contains("worker reply deadline expired"));
    assert!(crate::network_retry::hosted_turn_stop(&error.to_string()).is_some());
    drop(stream);
    assert!(matches!(read(&mut original).await, Frame::Cancel { id: call } if call == id));
    assert_eq!(client.pending_count(), 0);
    unregister_session_worker(session).await;
    assert!(
        timeout(LIMIT, transport::read_frame(&mut replacement))
            .await
            .unwrap()
            .unwrap()
            .is_none()
    );
}

async fn finish_inference(peer: &mut Peer, id: u64, stream: EventStream) -> Vec<StreamEvent> {
    send(peer, Frame::InferEnd { id, error: None }).await;
    timeout(LIMIT, stream.try_collect()).await.unwrap().unwrap()
}

fn usage(input: u64) -> StreamEvent {
    StreamEvent::TokenUsage {
        input_tokens: Some(input),
        output_tokens: Some(2),
        cache_read_input_tokens: Some(30),
        cache_creation_input_tokens: Some(5),
    }
}

#[derive(Clone)]
struct UsageTransport(Arc<StdMutex<&'static str>>);

#[async_trait::async_trait]
impl Provider for UsageTransport {
    fn name(&self) -> &str {
        *self.0.lock().unwrap()
    }
    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
    async fn complete(
        &self,
        _: &[crate::message::Message],
        _: &[crate::message::ToolDefinition],
        _: &str,
        _: Option<&str>,
    ) -> Result<EventStream> {
        let selection = self.0.clone();
        Ok(Box::pin(async_stream::stream! {
            yield Ok(StreamEvent::ServingRoute {
                model: "local-only".into(),
                auth_method: jcode_provider_core::ServingAuth::ApiKey,
            });
            yield Ok(StreamEvent::InputIncludesCache(false));
            yield Ok(usage(90));
            yield Ok(StreamEvent::MeteredCost(Some(123_456)));
            // A different fork changes the selection, not this RPC's transport.
            *selection.lock().unwrap() = "other";
            yield Ok(StreamEvent::RetryRollback { attempt: 1, max: 2 });
            yield Ok(StreamEvent::InputIncludesCache(true));
            yield Ok(usage(100));
            yield Ok(StreamEvent::MeteredCost(None));
        }))
    }
}

#[tokio::test]
async fn reverse_usage_round_trip_keeps_transport_layout_but_not_prices_across_retry() {
    let session = "transport::usage-layout";
    let (_, mut peer) = attach(session).await;
    for (name, layout) in [
        ("OpenRouter", Some(true)),
        ("Claude", Some(false)),
        ("unknown", None),
    ] {
        let (id, stream) = open(session, &mut peer, &Callbacks::default()).await;
        let provider = UsageTransport(Arc::new(StdMutex::new(name)));
        let local = provider.complete(&[], &[], "", None).await.unwrap();
        let (tx, rx) = mpsc::unbounded_channel();
        worker_callbacks::ReturnPaths::default()
            .forward(
                id,
                &provider,
                Some(inference::Mode::default()),
                local,
                &inference_jobs::Output::Direct(tx.clone()),
            )
            .await
            .unwrap();
        drop(tx);

        // Inspect the actual worker bytes, including fields the gateway might ignore.
        let mut bytes = Vec::new();
        transport::write_frames(&mut bytes, rx, Wire::Json)
            .await
            .unwrap();
        peer.get_mut().write_all(&bytes).await.unwrap();
        let mut frames = serde_json::Deserializer::from_slice(&bytes).into_iter::<Value>();
        let mut events = finish_inference(&mut peer, id, stream).await.into_iter();

        for (event, bit) in [
            (usage(90), layout),
            (StreamEvent::RetryRollback { attempt: 1, max: 2 }, None),
            (usage(100), layout),
        ] {
            let mut wire = serde_json::json!({"type": "infer_event", "id": id, "event": event});
            if let Some(bit) = bit {
                wire["input_includes_cache"] = Value::Bool(bit);
                assert!(matches!(
                    events.next(), Some(StreamEvent::InputIncludesCache(actual)) if actual == bit
                ));
            }
            assert_eq!(frames.next().unwrap().unwrap(), wire, "{name}");
            assert_eq!(
                serde_json::to_value(events.next().unwrap()).unwrap(),
                wire["event"],
                "{name}"
            );
        }
        assert!(
            frames.next().is_none(),
            "unexpected worker frame for {name}"
        );
        assert!(
            events.next().is_none(),
            "unexpected gateway event for {name}"
        );
    }
    unregister_session_worker(session).await;
}

#[tokio::test]
async fn reverse_usage_legacy_frame_does_not_inherit_layout_from_a_non_usage_frame() {
    let session = "transport::legacy-usage";
    let (_, mut peer) = attach(session).await;
    let (id, stream) = open(session, &mut peer, &Callbacks::default()).await;
    for wire in [
        serde_json::json!({
            "type": "infer_event", "id": id, "input_includes_cache": true,
            "event": {"RetryRollback": {"attempt": 1, "max": 2}}
        }),
        serde_json::json!({
            "type": "infer_event", "id": id,
            "event": {"TokenUsage": {"input_tokens": 60, "cache_read_input_tokens": 20}}
        }),
    ] {
        peer.get_mut()
            .write_all(format!("{wire}\n").as_bytes())
            .await
            .unwrap();
    }
    let events = finish_inference(&mut peer, id, stream).await;
    assert!(matches!(
        events.as_slice(),
        [
            StreamEvent::RetryRollback { .. },
            StreamEvent::TokenUsage {
                input_tokens: Some(60),
                cache_read_input_tokens: Some(20),
                ..
            }
        ]
    ));
    unregister_session_worker(session).await;
}

#[tokio::test]
async fn replacing_the_dispatch_slot_preserves_the_original_callback_socket() {
    let session = "transport::rotating-callback";
    let (_, mut original) = attach(session).await;
    let slot = Callbacks::new(false, true);
    let (id, mut stream) = open(session, &mut original, &slot).await;
    send(&mut original, callback(id)).await;
    assert!(matches!(
        timeout(LIMIT, stream.next()).await.unwrap(),
        Some(Ok(StreamEvent::NativeToolCall { .. }))
    ));
    // No Arc other than the pending request keeps the original Client alive.
    let (replacement, mut next) = attach(session).await;
    slot.sender()
        .unwrap()
        .send(NativeToolResult::success("same-id".into(), "first".into()))
        .await
        .unwrap();
    let finish = tokio::spawn(async move { stream.next().await });
    assert!(
        matches!(read(&mut original).await, Frame::InferReceipt {id: reply, content, ..} if reply == id && content == "first")
    );
    send(&mut original, Frame::InferEnd { id, error: None }).await;
    assert!(timeout(LIMIT, finish).await.unwrap().unwrap().is_none());
    assert!(
        timeout(LIMIT, transport::read_frame(&mut original))
            .await
            .unwrap()
            .unwrap()
            .is_none()
    );
    let mut request = replacement.submit(hook(1)).unwrap();
    assert!(matches!(
        read(&mut next).await,
        Frame::RunHook { id: 1, .. }
    ));
    send(&mut next, hook_result(1)).await;
    assert!(matches!(
        request.recv(LIMIT).await.unwrap(),
        Frame::HookResult { id: 1, .. }
    ));
    unregister_session_worker(session).await;
}

#[tokio::test]
async fn identical_callback_ids_on_two_inferences_do_not_cross_or_outlive_the_socket() {
    let session = "transport::callback-routing";
    let (client, mut peer) = attach(session).await;
    let a = Callbacks::new(false, true);
    let b = Callbacks::new(false, true);
    let (id_a, mut first) = open(session, &mut peer, &a).await;
    let (id_b, mut second) = open(session, &mut peer, &b).await;
    send(&mut peer, callback(id_b)).await;
    send(&mut peer, callback(id_a)).await;
    for s in [&mut first, &mut second] {
        assert!(matches!(
            timeout(LIMIT, s.next()).await.unwrap(),
            Some(Ok(StreamEvent::NativeToolCall { .. }))
        ));
    }
    let tx_a = a.sender().unwrap();
    b.sender()
        .unwrap()
        .send(NativeToolResult::error("same-id".into(), "second".into()))
        .await
        .unwrap();
    let handle = tokio::spawn(async move { second.next().await });
    assert!(
        matches!(read(&mut peer).await,Frame::InferReceipt{id,request_id,content,is_error:true} if id==id_b && request_id=="same-id" && content=="second")
    );
    send(
        &mut peer,
        Frame::InferEnd {
            id: id_b,
            error: None,
        },
    )
    .await;
    assert!(handle.await.unwrap().is_none());
    assert!(b.sender().is_none());
    // The first stream is not being polled while the foreground tool runs.
    drop(peer);
    timeout(LIMIT, tx_a.closed()).await.unwrap();
    assert!(first.next().await.unwrap().is_err());
    assert_eq!(client.pending_count(), 0);
    unregister_session_worker(session).await;
}

#[tokio::test]
async fn legacy_callback_and_mismatched_receipt_never_get_forwarded() {
    let session = "transport::legacy-callback";
    let (client, mut peer) = attach(session).await;
    let callbacks = Callbacks::new(false, true);
    for legacy in [true, false] {
        let (id, mut stream) = open(session, &mut peer, &callbacks).await;
        if legacy {
            let event = StreamEvent::NativeToolCall {
                request_id: "x".into(),
                tool_name: "write".into(),
                input: serde_json::json!({}),
            };
            send(
                &mut peer,
                Frame::InferEvent {
                    id,
                    input_includes_cache: None,
                    event: Box::new(event),
                },
            )
            .await;
        } else {
            send(&mut peer, callback(id)).await;
            assert!(stream.next().await.unwrap().is_ok());
            callbacks
                .sender()
                .unwrap()
                .send(NativeToolResult::success("wrong".into(), "result".into()))
                .await
                .unwrap();
        }
        let err = timeout(LIMIT, stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert!(crate::network_retry::hosted_turn_stop(&err.to_string()).is_some());
        drop(stream);
        assert!(matches!(read(&mut peer).await,Frame::Cancel{id:cancel} if cancel==id));
        assert_eq!(client.pending_count(), 0);
    }
    unregister_session_worker(session).await;
}

#[tokio::test]
async fn cancelling_an_active_callback_releases_the_return_channel_and_rpc() {
    let session = "transport::callback-drop";
    let (client, mut peer) = attach(session).await;
    let slot = Callbacks::new(false, true);
    let (id, mut stream) = open(session, &mut peer, &slot).await;
    send(&mut peer, callback(id)).await;
    assert!(stream.next().await.unwrap().is_ok());
    let sender = slot.sender().unwrap();
    drop(stream);
    assert!(matches!(read(&mut peer).await,Frame::Cancel{id:cancel} if cancel==id));
    timeout(LIMIT, sender.closed()).await.unwrap();
    assert_eq!(client.pending_count(), 0);
    unregister_session_worker(session).await;
}
