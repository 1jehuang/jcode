use super::*;
use std::future::Future;
use tokio::net::UnixListener;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

const SESSION: &str = "session_poke_reconnect";

struct FakeConn {
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
    requests: Option<Arc<std::sync::Mutex<Vec<Request>>>>,
}

impl FakeConn {
    async fn accept(
        listener: &UnixListener,
        requests: Arc<std::sync::Mutex<Vec<Request>>>,
    ) -> Self {
        let (stream, _) = listener.accept().await.unwrap();
        let (reader, writer) = stream.into_split();
        Self {
            reader: BufReader::new(reader),
            writer,
            requests: Some(requests),
        }
    }

    /// Wrap an already-connected daemon end without a request recorder.
    fn from_stream(stream: tokio::net::UnixStream) -> Self {
        let (reader, writer) = stream.into_split();
        Self {
            reader: BufReader::new(reader),
            writer,
            requests: None,
        }
    }

    async fn read(&mut self) -> Request {
        let mut line = String::new();
        self.reader.read_line(&mut line).await.unwrap();
        let request: Request = serde_json::from_str(&line).unwrap();
        if let Some(requests) = &self.requests {
            requests.lock().unwrap().push(request.clone());
        }
        request
    }

    async fn write(&mut self, event: Value) {
        self.writer
            .write_all(format!("{event}\n").as_bytes())
            .await
            .unwrap();
    }

    /// Answer the subscription a reattaching ACP session sends, then
    /// hand back the connection for scripted exchanges.
    async fn accept_reattach(
        listener: &UnixListener,
        requests: Arc<std::sync::Mutex<Vec<Request>>>,
    ) -> Self {
        let mut conn = Self::accept(listener, requests).await;
        let Request::Subscribe {
            id,
            target_session_id,
            ..
        } = conn.read().await
        else {
            panic!("expected a reattach subscription");
        };
        assert_eq!(target_session_id.as_deref(), Some(SESSION));
        conn.write(json!({
            "type": "history", "id": id, "session_id": SESSION,
            "messages": [], "provider_model": "reattached-model",
        }))
        .await;
        conn.write(json!({"type": "done", "id": id})).await;
        conn
    }

    /// Serve one poke runtime command with `data`/`message`.
    async fn serve_poke(&mut self, data: Value, message: &str) {
        let Request::RuntimeCommand { id, .. } = self.read().await else {
            panic!("expected a poke runtime command");
        };
        self.write(json!({
            "type": "runtime_command_result", "id": id,
            "command": "poke", "data": data, "message": message,
        }))
        .await;
    }

    /// Consume the `Cancel` request `session/cancel` writes to the daemon
    /// while the exchange owns the reader.
    async fn serve_cancel_ack(&mut self) {
        let Request::Cancel { .. } = self.read().await else {
            panic!("expected the cancel request");
        };
    }
}

struct Harness {
    runtime: AcpRuntime,
    listener: UnixListener,
    output: BufReader<tokio::io::DuplexStream>,
    _dir: tempfile::TempDir,
}

impl Harness {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("daemon.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let (sink, output) = tokio::io::duplex(1 << 16);
        let mut runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);
        runtime.socket_override = Some(socket);
        runtime.stdout = Arc::new(Mutex::new(Box::new(sink)));
        Self {
            runtime,
            listener,
            output: BufReader::new(output),
            _dir: dir,
        }
    }

    /// A registered ACP session plus the daemon end of its connection,
    /// already wrapped as a FakeConn.
    async fn session(&self) -> (Arc<DaemonSession>, FakeConn) {
        let (connected, conn) = tokio::join!(
            self.runtime.connect_daemon(),
            listener_accept(&self.listener),
        );
        let (reader, writer) = connected.unwrap();
        let session = Arc::new(
            DaemonSession::new(SESSION.to_string(), reader, writer, 2)
                .with_working_dir(PathBuf::from("/acp-test")),
        );
        self.runtime
            .sessions
            .lock()
            .await
            .insert(SESSION.into(), Arc::clone(&session));
        let conn = FakeConn::from_stream(conn);
        (session, conn)
    }

    /// Run `/poke <arg>` as if dispatched from run_prompt, with the
    /// prompt-ownership claim handle_session_prompt takes.
    async fn poke(
        &self,
        session: &Arc<DaemonSession>,
        rpc_id: u64,
        arg: Option<&str>,
    ) -> Result<()> {
        session.prompt_running.store(true, Ordering::SeqCst);
        self.runtime
            .run_poke_command(json!(rpc_id), Arc::clone(session), arg.map(str::to_string))
            .await
    }

    async fn next_output(&mut self) -> Value {
        let mut line = String::new();
        self.output.read_line(&mut line).await.unwrap();
        serde_json::from_str(&line).unwrap()
    }
}

async fn listener_accept(listener: &UnixListener) -> tokio::net::UnixStream {
    listener.accept().await.unwrap().0
}

async fn timed<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(10), future)
        .await
        .expect("poke reconnect test timed out")
}

async fn expect_reattach_update(output: &mut BufReader<tokio::io::DuplexStream>) {
    let mut line = String::new();
    timed(async {
        use tokio::io::AsyncBufReadExt;
        output.read_line(&mut line).await.unwrap();
    })
    .await;
    let update: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        update["params"]["update"]["sessionUpdate"], "config_option_update",
        "expected the reattach's config option update first, got: {update}"
    );
}

#[tokio::test]
async fn poke_status_on_dead_idle_socket_reattaches_and_retries() {
    let mut harness = Harness::new();
    let (session, first) = harness.session().await;
    // The daemon restarts while the session is idle: its socket end closes.
    drop(first);

    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let daemon = async {
        let mut conn = FakeConn::accept_reattach(&harness.listener, Arc::clone(&requests)).await;
        conn.serve_poke(json!({"started": false}), "poke is on, no turn in flight")
            .await;
        conn
    };
    let (result, _conn) =
        timed(async { tokio::join!(harness.poke(&session, 7, Some("status")), daemon) }).await;
    result.expect("/poke status after a daemon restart must reattach and succeed");

    expect_reattach_update(&mut harness.output).await;
    let notification = timed(harness.next_output()).await;
    assert_eq!(notification["method"], "session/update");
    assert_eq!(
        notification["params"]["update"]["content"]["text"],
        "poke is on, no turn in flight"
    );
    let response = timed(harness.next_output()).await;
    assert_eq!(response["id"], 7);
    assert_eq!(response["result"]["stopReason"], "end_turn");
    assert!(!session.prompt_running.load(Ordering::SeqCst));

    // The retried control ran on the reattached connection: subscribe
    // plus exactly one poke runtime command.
    let requests = requests.lock().unwrap();
    assert_eq!(
        requests.len(),
        2,
        "requests seen by the daemon: {requests:?}"
    );
    assert!(matches!(requests[0], Request::Subscribe { .. }));
    assert!(matches!(requests[1], Request::RuntimeCommand { .. }));
}

/// A bare `/poke` can start a follow-up turn on the daemon side before the
/// connection drops, so after a reconnect it must never be resent: the
/// client gets the original failure and keeps the reattached session.
#[tokio::test]
async fn bare_poke_on_dead_socket_reattaches_but_never_resends() {
    let mut harness = Harness::new();
    let (session, first) = harness.session().await;
    drop(first);

    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let daemon = async {
        let conn = FakeConn::accept_reattach(&harness.listener, Arc::clone(&requests)).await;
        // Nothing else is served: any resent poke would hang the test.
        conn
    };
    let (result, _conn) =
        timed(async { tokio::join!(harness.poke(&session, 7, None), daemon) }).await;
    result.expect("the poke error path must reply, not propagate");

    expect_reattach_update(&mut harness.output).await;
    let response = timed(harness.next_output()).await;
    assert_eq!(response["id"], 7);
    let error = response["error"]["message"].as_str().unwrap_or("");
    assert!(
        error.to_ascii_lowercase().contains("disconnected")
            || error.to_ascii_lowercase().contains("broken pipe"),
        "expected the original disconnect failure, got: {error}"
    );
    assert!(!session.prompt_running.load(Ordering::SeqCst));

    // The reattached connection saw only the subscription: the bare poke
    // was never resent.
    let requests = requests.lock().unwrap();
    assert_eq!(
        requests.len(),
        1,
        "bare /poke must not be resent after a reconnect, saw: {requests:?}"
    );
    assert!(matches!(requests[0], Request::Subscribe { .. }));
}

/// A poke control forwarded mid-stream must still finish when the
/// streaming turn ends first: the idle drain routes the daemon's late
/// reply to the pending ACP request instead of dropping it.
#[tokio::test]
async fn pending_poke_reply_settles_after_turn_ends() {
    let mut harness = Harness::new();
    let (session, mut conn) = harness.session().await;
    // The poke harness wires the session directly into the runtime
    // without the register path, so start the idle drain by hand.
    harness.runtime.start_idle_drain(&session);

    // The control was forwarded mid-stream; the turn ended before the
    // daemon answered, so only the pending mapping survives.
    session
        .pending_poke_replies
        .lock()
        .await
        .insert(3, json!(9));

    // Daemon answers after the turn ended; the idle drain is running.
    conn.write(json!({
        "type": "runtime_command_result", "id": 3,
        "command": "poke", "data": {"started": false},
        "message": "poke is off",
    }))
    .await;

    let notification = timed(harness.next_output()).await;
    assert_eq!(notification["method"], "session/update");
    assert_eq!(
        notification["params"]["update"]["content"]["text"],
        "poke is off"
    );
    let response = timed(harness.next_output()).await;
    assert_eq!(response["id"], 9);
    assert_eq!(response["result"]["stopReason"], "end_turn");
    assert!(
        session.pending_poke_replies.lock().await.is_empty(),
        "the settled reply must leave the pending map"
    );
}

/// Closing the session rejects poke controls still awaiting their daemon
/// reply instead of leaving their ACP requests pending forever.
#[tokio::test]
async fn session_close_rejects_pending_poke_replies() {
    let mut harness = Harness::new();
    let (session, _conn) = harness.session().await;
    session
        .pending_poke_replies
        .lock()
        .await
        .insert(3, json!(9));

    harness.runtime.reject_pending_poke_replies(&session).await;

    let response = timed(harness.next_output()).await;
    assert_eq!(response["id"], 9);
    assert_eq!(response["error"]["code"], JSONRPC_SERVER_ERROR);
    assert!(
        session.pending_poke_replies.lock().await.is_empty(),
        "rejected replies must leave the pending map"
    );
}

/// A `session/cancel` that arrives while the poke exchange owns the reader
/// must be honoured: the daemon already saw the cancel, so the follow-up
/// turn reports cancelled instead of being streamed to the client.
#[tokio::test]
async fn cancel_during_poke_exchange_is_honoured() {
    let mut harness = Harness::new();
    let (session, mut conn) = harness.session().await;

    let daemon = async {
        let Request::RuntimeCommand { id, .. } = conn.read().await else {
            panic!("expected a poke runtime command");
        };
        // The cancel lands while the exchange owns the reader.
        harness
            .runtime
            .handle_session_cancel(JsonRpcMessage {
                id: None,
                method: Some("session/cancel".into()),
                params: json!({"sessionId": SESSION}),
            })
            .await
            .unwrap();
        // The daemon answers the control and starts the follow-up turn,
        // which still emits trailing output before its terminal events.
        conn.write(json!({
            "type": "runtime_command_result", "id": id,
            "command": "poke", "data": {"started": true},
            "message": "continuing now",
        }))
        .await;
        conn.serve_cancel_ack().await;
        conn.write(json!({
            "type": "text_delta", "id": id, "text": "trailing",
        }))
        .await;
        conn.write(json!({"type": "interrupted", "id": id})).await;
        conn.write(json!({"type": "done", "id": id})).await;
        conn
    };
    let (result, mut conn) =
        timed(async { tokio::join!(harness.poke(&session, 7, None), daemon) }).await;
    result.expect("a cancelled poke follow-up must complete, not fail");

    // The poke control's message is forwarded, then the follow-up's
    // trailing output streams through the same reader before the
    // cancelled response is written.
    let notification = timed(harness.next_output()).await;
    assert_eq!(notification["method"], "session/update");
    let trailing = timed(harness.next_output()).await;
    assert_eq!(
        trailing["params"]["update"]["sessionUpdate"], "agent_message_chunk",
        "trailing follow-up output must be streamed, not dropped"
    );
    assert_eq!(
        trailing["params"]["update"]["content"],
        json!({"type": "text", "text": "trailing"})
    );
    let response = timed(harness.next_output()).await;
    assert_eq!(response["id"], 7);
    assert_eq!(
        response["result"]["stopReason"], "cancelled",
        "a cancel during the exchange must be honoured, got: {response}"
    );
    assert!(!session.prompt_running.load(Ordering::SeqCst));

    // No follow-up turn events were streamed after the cancel.
    let mut line = String::new();
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(50),
            conn.reader.read_line(&mut line),
        )
        .await
        .is_err(),
        "unexpected data after cancel: {line}"
    );

    // The cancelled state must not poison the next prompt.
    let daemon = async {
        let Request::Message { id, content, .. } = conn.read().await else {
            panic!("expected the next prompt");
        };
        assert_eq!(content, "hello");
        conn.write(json!({"type": "ack", "id": id})).await;
        conn.write(json!({"type": "done", "id": id})).await;
        conn
    };
    session.prompt_running.store(true, Ordering::SeqCst);
    let (result, _conn) = timed(async {
        tokio::join!(
            harness.runtime.run_prompt(
                json!(8),
                Arc::clone(&session),
                "hello".into(),
                vec![],
                None,
            ),
            daemon
        )
    })
    .await;
    result.expect("cancellation must not poison the next prompt");
    let response = timed(harness.next_output()).await;
    assert_eq!(response["result"]["stopReason"], "end_turn");
}

/// Same guarantee for the queued drain path: a queued bare `/poke` that
/// starts a turn while a cancel arrives mid-exchange streams the
/// follow-up's remaining output to its terminal event, then replies
/// cancelled.
#[tokio::test]
async fn cancel_during_queued_poke_exchange_is_honoured() {
    let mut harness = Harness::new();
    let (session, mut conn) = harness.session().await;
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    conn.requests = Some(Arc::clone(&requests));

    session
        .queued_poke_commands
        .lock()
        .await
        .push_back((json!(7), None));
    // Simulate the turn's cleanup releasing ownership before the drain.
    session.prompt_running.store(false, Ordering::SeqCst);

    let daemon = async {
        let Request::RuntimeCommand { id, .. } = conn.read().await else {
            panic!("expected a poke runtime command");
        };
        harness
            .runtime
            .handle_session_cancel(JsonRpcMessage {
                id: None,
                method: Some("session/cancel".into()),
                params: json!({"sessionId": SESSION}),
            })
            .await
            .unwrap();
        conn.write(json!({
            "type": "runtime_command_result", "id": id,
            "command": "poke", "data": {"started": true},
            "message": "continuing now",
        }))
        .await;
        conn.serve_cancel_ack().await;
        conn.write(json!({
            "type": "text_delta", "id": id, "text": "trailing",
        }))
        .await;
        conn.write(json!({"type": "interrupted", "id": id})).await;
        conn.write(json!({"type": "done", "id": id})).await;
        conn
    };
    let (result, mut conn) =
        timed(async { tokio::join!(harness.runtime.drain_queued_poke_commands(&session), daemon) })
            .await;
    result.expect("the drain must settle the queued poke");

    let notification = timed(harness.next_output()).await;
    assert_eq!(notification["method"], "session/update");
    let trailing = timed(harness.next_output()).await;
    assert_eq!(
        trailing["params"]["update"]["sessionUpdate"], "agent_message_chunk",
        "trailing follow-up output must be streamed, not dropped"
    );
    let response = timed(harness.next_output()).await;
    assert_eq!(response["id"], 7);
    assert_eq!(
        response["result"]["stopReason"], "cancelled",
        "a cancel during the queued exchange must be honoured, got: {response}"
    );
    assert!(!session.prompt_running.load(Ordering::SeqCst));
    assert!(session.queued_poke_commands.lock().await.is_empty());

    // No follow-up turn events were streamed after the cancel.
    let mut line = String::new();
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(50),
            conn.reader.read_line(&mut line),
        )
        .await
        .is_err(),
        "unexpected data after cancel: {line}"
    );
}

/// `/poke off` queued while a turn streams must not wait for the whole
/// continuation loop: the stream forwards it to the daemon mid-turn and
/// routes the reply back through the same reader, so the control takes
/// effect between model turns and the client gets its response early.
#[tokio::test]
async fn queued_poke_control_is_forwarded_mid_stream() {
    let mut harness = Harness::new();
    let (session, mut conn) = harness.session().await;

    session.prompt_running.store(true, Ordering::SeqCst);
    session
        .queued_poke_commands
        .lock()
        .await
        .push_back((json!(9), Some("off".into())));
    *session.active_prompt_id.lock().await = Some(1);

    let daemon = async {
        // The running turn's first event reaches the reader, then the
        // stream forwards the queued control before its next read.
        conn.write(json!({"type": "text_delta", "id": 1, "text": "turn"}))
            .await;
        let Request::RuntimeCommand { id, args, .. } = conn.read().await else {
            panic!("expected the forwarded poke control");
        };
        assert_eq!(args, vec!["off".to_string()]);
        conn.write(json!({
            "type": "text_delta", "id": 1, "text": " more",
        }))
        .await;
        conn.write(json!({
            "type": "runtime_command_result", "id": id,
            "command": "poke", "data": {"started": false},
            "message": "poke disabled",
        }))
        .await;
        conn.write(json!({"type": "done", "id": 1})).await;
        conn
    };
    let (result, _conn) = timed(async {
        tokio::join!(
            harness
                .runtime
                .stream_turn_until_done(&session, json!(1), 1, TurnOutcome::default(),),
            daemon,
        )
    })
    .await;
    result.expect("the streamed turn must complete");

    // Turn output still streams, and the control's reply lands as an
    // update plus its own response before the turn's terminal response.
    for text in ["turn", " more"] {
        let chunk = timed(harness.next_output()).await;
        assert_eq!(
            chunk["params"]["update"]["sessionUpdate"],
            "agent_message_chunk"
        );
        assert_eq!(
            chunk["params"]["update"]["content"],
            json!({"type": "text", "text": text})
        );
    }
    let notice = timed(harness.next_output()).await;
    assert_eq!(
        notice["params"]["update"]["content"],
        json!({"type": "text", "text": "poke disabled"})
    );
    let control = timed(harness.next_output()).await;
    assert_eq!(control["id"], 9);
    assert_eq!(control["result"]["stopReason"], "end_turn");
    let response = timed(harness.next_output()).await;
    assert_eq!(response["id"], 1);
    assert_eq!(response["result"]["stopReason"], "end_turn");
    assert!(!session.prompt_running.load(Ordering::SeqCst));
    assert!(session.queued_poke_commands.lock().await.is_empty());
}

/// A turn-starting control queued mid-stream stays for the end-of-turn
/// drain: forwarding it after the daemon finished the old turn would
/// start a new turn whose `started: true` the mid-stream reply route
/// discards, orphaning its output and cancel.
#[tokio::test]
async fn bare_poke_queued_mid_stream_waits_for_turn_end() {
    let mut harness = Harness::new();
    let (session, mut conn) = harness.session().await;

    session.prompt_running.store(true, Ordering::SeqCst);
    session
        .queued_poke_commands
        .lock()
        .await
        .push_back((json!(9), None));
    *session.active_prompt_id.lock().await = Some(1);

    let daemon = async {
        // The running turn streams to completion; the queued bare /poke
        // must NOT be forwarded mid-stream, so no RuntimeCommand is read
        // before the turn's done event.
        conn.write(json!({"type": "text_delta", "id": 1, "text": "turn"}))
            .await;
        conn.write(json!({"type": "done", "id": 1})).await;
        // Now the turn is over and the drain claims the session: the
        // bare /poke reaches the idle daemon, which starts a follow-up
        // turn under the same request id. No new prompt request is sent
        // by the client; the follow-up's events stream under that id.
        let Request::RuntimeCommand { id, .. } = conn.read().await else {
            panic!("expected the queued bare poke runtime command");
        };
        conn.write(json!({
            "type": "runtime_command_result", "id": id,
            "command": "poke", "data": {"started": true},
            "message": "poke is on, continuing",
        }))
        .await;
        conn.write(json!({
            "type": "text_delta", "id": id, "text": "follow-up",
        }))
        .await;
        conn.write(json!({"type": "done", "id": id})).await;
        conn
    };
    let (result, _conn) = timed(async {
        tokio::join!(
            harness
                .runtime
                .stream_turn_until_done(&session, json!(1), 1, TurnOutcome::default(),),
            daemon,
        )
    })
    .await;
    result.expect("the first turn plus the drained poke must complete");

    // First turn's output, then its end_turn response.
    let chunk = timed(harness.next_output()).await;
    assert_eq!(
        chunk["params"]["update"]["sessionUpdate"],
        "agent_message_chunk"
    );
    let first_done = timed(harness.next_output()).await;
    assert_eq!(first_done["id"], 1);
    assert_eq!(first_done["result"]["stopReason"], "end_turn");
    // The poke's message lands as an update, its follow-up streams, and
    // its terminal response reports end_turn for the started turn.
    let notice = timed(harness.next_output()).await;
    assert_eq!(
        notice["params"]["update"]["content"]["text"],
        "poke is on, continuing"
    );
    let followup = timed(harness.next_output()).await;
    assert_eq!(
        followup["params"]["update"]["sessionUpdate"],
        "agent_message_chunk"
    );
    let response = timed(harness.next_output()).await;
    assert_eq!(response["id"], 9, "the poke request settles, not orphans");
    assert_eq!(response["result"]["stopReason"], "end_turn");
    assert!(!session.prompt_running.load(Ordering::SeqCst));
    assert!(session.queued_poke_commands.lock().await.is_empty());
}

/// A turn-starting control at the front of the queue must not block the
/// controls behind it: the old front-gate returned as soon as the front entry
/// could start a turn, so a queued bare `/poke` kept a later `/poke off` from
/// reaching the daemon until the whole loop finished, spending tokens while
/// the stop request waited (greptile PRRT_kwDOQz8JRs7KIats). The non-starting
/// control is forwarded mid-stream past the bare poke. A forwarded stop also
/// supersedes the older restart, so the drain never replays it: the fake
/// daemon answers the real handler's shape (`started: true` plus a started
/// turn) for a replayed restart, which the queue must never request
/// (greptile PRRT_kwDOQz8JRs7KJKUa).
#[tokio::test]
async fn poke_off_behind_a_bare_poke_is_forwarded_mid_stream() {
    let mut harness = Harness::new();
    let (session, mut conn) = harness.session().await;

    session.prompt_running.store(true, Ordering::SeqCst);
    {
        let mut queue = session.queued_poke_commands.lock().await;
        queue.push_back((json!(10), None));
        queue.push_back((json!(9), Some("off".into())));
    }
    *session.active_prompt_id.lock().await = Some(1);

    let daemon = async {
        // The running turn's first event reaches the reader, then the
        // stream forwards the queued /poke off even though the bare /poke
        // sits in front of it.
        conn.write(json!({"type": "text_delta", "id": 1, "text": "turn"}))
            .await;
        let Request::RuntimeCommand { id, args, .. } = conn.read().await else {
            panic!("expected the forwarded /poke off control");
        };
        assert_eq!(args, vec!["off".to_string()]);
        conn.write(json!({
            "type": "runtime_command_result", "id": id,
            "command": "poke", "data": {"started": false},
            "message": "poke disabled",
        }))
        .await;
        conn.write(json!({"type": "done", "id": 1})).await;
        // The bare /poke was superseded by the forwarded stop: the drain
        // must never send it. The daemon would run the real handler's shape
        // (re-enable poke and start a turn), so any runtime command here is
        // a replay the fix failed to prevent. Nothing else may arrive either.
        let unexpected =
            tokio::time::timeout(std::time::Duration::from_millis(300), conn.read()).await;
        assert!(
            unexpected.is_err(),
            "the superseded bare /poke must not be replayed to the daemon"
        );
        conn
    };
    let (result, _conn) = timed(async {
        tokio::join!(
            harness
                .runtime
                .stream_turn_until_done(&session, json!(1), 1, TurnOutcome::default(),),
            daemon,
        )
    })
    .await;
    result.expect("the streamed turn must complete");

    // The superseded bare /poke settles first, while its stop is still
    // being forwarded: a notice explaining why it was not sent, then its
    // terminal response. The stream then relays the turn chunk, the stop's
    // own notice, and its response before the turn's terminal response.
    let bare_notice = timed(harness.next_output()).await;
    assert_eq!(
        bare_notice["params"]["update"]["content"]["text"],
        "Superseded by a later poke stop: poke was not sent, poke stays off"
    );
    let bare = timed(harness.next_output()).await;
    assert_eq!(bare["id"], 10);
    assert_eq!(bare["result"]["stopReason"], "end_turn");
    let chunk = timed(harness.next_output()).await;
    assert_eq!(
        chunk["params"]["update"]["sessionUpdate"],
        "agent_message_chunk"
    );
    let notice = timed(harness.next_output()).await;
    assert_eq!(
        notice["params"]["update"]["content"],
        json!({"type": "text", "text": "poke disabled"})
    );
    let control = timed(harness.next_output()).await;
    assert_eq!(control["id"], 9);
    assert_eq!(control["result"]["stopReason"], "end_turn");
    // The turn's own terminal response closes the stream.
    let response = timed(harness.next_output()).await;
    assert_eq!(response["id"], 1);
    assert_eq!(response["result"]["stopReason"], "end_turn");
    assert!(session.queued_poke_commands.lock().await.is_empty());
    assert!(!session.prompt_running.load(Ordering::SeqCst));
}

/// The started=false early return is unchanged: a mid-exchange cancel
/// during a status exchange still lets the control complete, and the
/// session is not poisoned for the next prompt.
#[tokio::test]
async fn cancel_during_status_exchange_leaves_session_usable() {
    let mut harness = Harness::new();
    let (session, mut conn) = harness.session().await;
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    conn.requests = Some(Arc::clone(&requests));

    let daemon = async {
        let Request::RuntimeCommand { .. } = conn.read().await else {
            panic!("expected a poke runtime command");
        };
        // The cancel lands while the exchange owns the prompt claim, so
        // handle_session_cancel forwards it to the daemon.
        harness
            .runtime
            .handle_session_cancel(JsonRpcMessage {
                id: None,
                method: Some("session/cancel".into()),
                params: json!({"sessionId": SESSION}),
            })
            .await
            .unwrap();
        conn.serve_cancel_ack().await;
        conn.write(json!({
            "type": "runtime_command_result",
            "id": 2,
            "command": "poke",
            "data": {"started": false},
            "message": "poke is off",
        }))
        .await;
        conn
    };
    let (result, mut conn) =
        timed(async { tokio::join!(harness.poke(&session, 7, Some("status")), daemon) }).await;
    result.expect("the status exchange must complete");

    let _notification = timed(harness.next_output()).await;
    let response = timed(harness.next_output()).await;
    assert_eq!(response["id"], 7);
    assert_eq!(response["result"]["stopReason"], "end_turn");
    assert!(!session.prompt_running.load(Ordering::SeqCst));

    // The next prompt runs normally.
    let daemon = async {
        let Request::Message { id, content, .. } = conn.read().await else {
            panic!("expected the next prompt");
        };
        assert_eq!(content, "hello");
        conn.write(json!({"type": "ack", "id": id})).await;
        conn.write(json!({"type": "done", "id": id})).await;
        conn
    };
    session.prompt_running.store(true, Ordering::SeqCst);
    let (result, _conn) = timed(async {
        tokio::join!(
            harness.runtime.run_prompt(
                json!(8),
                Arc::clone(&session),
                "hello".into(),
                vec![],
                None,
            ),
            daemon
        )
    })
    .await;
    result.expect("the next prompt must run normally");
    let response = timed(harness.next_output()).await;
    assert_eq!(response["result"]["stopReason"], "end_turn");
}
