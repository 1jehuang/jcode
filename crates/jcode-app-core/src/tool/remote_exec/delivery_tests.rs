use super::*;
use crate::message::StreamEvent;
use crate::provider::NativeToolResult;
use futures::StreamExt;
use tokio::io::{DuplexStream, duplex, split};
use tokio::time::{Duration, timeout};

type Peer = BufReader<DuplexStream>;
const LIMIT: Duration = Duration::from_secs(5);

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
        let (client, closed) = spawn_client_io(r, w, None, None, None);
        let mut peer = BufReader::new(peer);
        let mut probe = client
            .submit(Frame::ProbeEnv {
                id: 1,
                working_dir: None,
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
    let (client, closed) = spawn_client_io(r, w, None, None, None);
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
async fn completed_worker_request_id_cannot_be_reused_for_another_write() {
    let dir = tempfile::tempdir().unwrap();
    let (worker, peer) = duplex(8192);
    let (r, w) = split(worker);
    let task = tokio::spawn(run_worker_inner(r, w, false));
    let mut peer = BufReader::new(peer);
    let write = |content: &str| Frame::Call {
        id: 7,
        name: "write".into(),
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

async fn open(
    session: &str,
    peer: &mut Peer,
    slot: &Callbacks,
) -> (u64, crate::provider::EventStream) {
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
