//! Reattach behaviour when the daemon restarts mid-session: idle sends and
//! config changes reattach transparently; a prompt the daemon already took is
//! never resent; failed reattaches become JSON-RPC errors, not process exits.

use super::session::DaemonSession;
use super::*;
use std::future::Future;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
use tokio::net::UnixListener;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

const SESSION: &str = "session_reconnect";

struct FakeConn {
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
}

impl FakeConn {
    async fn accept(listener: &UnixListener) -> Self {
        let (stream, _) = listener.accept().await.unwrap();
        let (reader, writer) = stream.into_split();
        Self {
            reader: BufReader::new(reader),
            writer,
        }
    }

    async fn read(&mut self) -> Request {
        let mut line = String::new();
        self.reader.read_line(&mut line).await.unwrap();
        serde_json::from_str(&line).unwrap()
    }

    async fn write(&mut self, event: Value) {
        self.writer
            .write_all(format!("{event}\n").as_bytes())
            .await
            .unwrap();
    }

    /// Answer the subscription a reattaching ACP session sends.
    async fn accept_reattach(listener: &UnixListener) -> Self {
        let mut conn = Self::accept(listener).await;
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

    /// Read one prompt and complete it immediately.
    async fn complete_prompt(&mut self) {
        let Request::Message { id, content, .. } = self.read().await else {
            panic!("expected the prompt message");
        };
        assert_eq!(content, "hello");
        self.write(json!({"type": "ack", "id": id})).await;
        self.write(json!({"type": "done", "id": id})).await;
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

    /// A registered ACP session plus the daemon end of its connection.
    async fn session(&self) -> (Arc<DaemonSession>, FakeConn) {
        let (connected, conn) = tokio::join!(
            self.runtime.connect_daemon(),
            FakeConn::accept(&self.listener)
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
        (session, conn)
    }

    async fn prompt(&self, session: &Arc<DaemonSession>) -> Result<()> {
        session.prompt_running.store(true, Ordering::SeqCst);
        self.runtime
            .run_prompt(json!(7), Arc::clone(session), "hello".into(), vec![], None)
            .await
    }

    async fn next_output(&mut self) -> Value {
        let mut line = String::new();
        self.output.read_line(&mut line).await.unwrap();
        serde_json::from_str(&line).unwrap()
    }

    async fn expect_reattach_update(&mut self) {
        let update = timed(self.next_output()).await;
        assert_eq!(
            update["params"]["update"]["sessionUpdate"],
            "config_option_update"
        );
        let options = update["params"]["update"]["configOptions"]
            .as_array()
            .unwrap();
        let model = options
            .iter()
            .find(|option| option["id"] == CONFIG_ID_MODEL)
            .unwrap();
        assert_eq!(model["currentValue"], "reattached-model");
    }
}

async fn timed<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(10), future)
        .await
        .expect("reconnect test timed out")
}

#[tokio::test]
async fn idle_session_reattaches_after_daemon_restart() {
    let mut harness = Harness::new();
    let (session, first) = harness.session().await;
    // The daemon restarts while the agent is idle: its end of the socket closes.
    drop(first);

    let daemon = async {
        let mut conn = FakeConn::accept_reattach(&harness.listener).await;
        conn.complete_prompt().await;
        conn
    };
    let (result, _conn) = timed(async { tokio::join!(harness.prompt(&session), daemon) }).await;
    result.expect("prompt after a daemon restart should reattach and succeed");

    harness.expect_reattach_update().await;
    let response = timed(harness.next_output()).await;
    assert_eq!(response["id"], 7);
    assert_eq!(response["result"]["stopReason"], "end_turn");
    assert_eq!(
        session.ui_state.lock().await.model.as_deref(),
        Some("reattached-model")
    );
    assert!(!session.prompt_running.load(Ordering::SeqCst));
}

#[tokio::test]
async fn model_config_option_reattaches_and_persists_default() {
    let mut harness = Harness::new();
    let (session, first) = harness.session().await;
    {
        let mut state = session.ui_state.lock().await;
        state.model = Some("old-model".into());
        state.available_models = vec!["picked-model".into()];
    }
    drop(first);

    let daemon = async {
        let mut conn = FakeConn::accept_reattach(&harness.listener).await;
        let Request::SetModel {
            id,
            model,
            persist_default,
        } = conn.read().await
        else {
            panic!("expected the retried model change");
        };
        assert_eq!(model, "picked-model");
        assert!(persist_default);
        conn.write(json!({
            "type": "model_changed",
            "id": id,
            "model": model,
        }))
        .await;
        conn
    };
    let message = JsonRpcMessage {
        id: Some(json!(3)),
        method: Some("session/set_config_option".into()),
        params: json!({
            "sessionId": SESSION,
            "configId": CONFIG_ID_MODEL,
            "value": "picked-model",
        }),
        result: None,
        error: None,
    };
    let (result, _conn) =
        timed(async { tokio::join!(harness.runtime.handle_set_config_option(message), daemon) })
            .await;
    result.expect("config option should recover after daemon disconnect");

    harness.expect_reattach_update().await;
    let response = timed(harness.next_output()).await;
    assert_eq!(response["id"], 3);
    assert_eq!(
        session.ui_state.lock().await.model.as_deref(),
        Some("picked-model")
    );
}

/// Once the daemon has read a prompt, whether it ran is unknown, so the
/// bridge must not resend it, with or without an Ack. The session must
/// still work for the next prompt.
#[tokio::test]
async fn prompt_taken_before_restart_is_not_resent_but_session_recovers() {
    for acked in [false, true] {
        let mut harness = Harness::new();
        let (session, mut first) = harness.session().await;

        let daemon = async {
            let Request::Message { id, .. } = first.read().await else {
                panic!("expected the prompt message");
            };
            if acked {
                first.write(json!({"type": "ack", "id": id})).await;
            }
            // The daemon restarts after taking the prompt.
            drop(first);
            FakeConn::accept_reattach(&harness.listener).await
        };
        let (result, mut conn) =
            timed(async { tokio::join!(harness.prompt(&session), daemon) }).await;
        let err = result.expect_err("a prompt the daemon took must not be resent");
        assert!(
            format!("{err:#}").contains("resend the prompt"),
            "unexpected error: {err}"
        );
        assert!(!session.prompt_running.load(Ordering::SeqCst));
        harness.expect_reattach_update().await;

        let (result, ()) =
            timed(async { tokio::join!(harness.prompt(&session), conn.complete_prompt()) }).await;
        result.expect("the reattached session should accept new prompts");
        let response = timed(harness.next_output()).await;
        assert_eq!(response["result"]["stopReason"], "end_turn");
    }
}

#[tokio::test]
async fn cancel_during_reattach_is_not_lost() {
    let mut harness = Harness::new();
    let (session, first) = harness.session().await;
    drop(first);

    let daemon = async {
        let mut conn = FakeConn::accept(&harness.listener).await;
        let Request::Subscribe { id, .. } = conn.read().await else {
            panic!("expected a reattach subscription");
        };
        // Cancel while the reattach waits on the daemon. The dead socket
        // cannot deliver it, so the retried prompt must honor it instead.
        harness
            .runtime
            .handle_session_cancel(JsonRpcMessage {
                id: None,
                method: Some("session/cancel".into()),
                params: json!({"sessionId": SESSION}),
                result: None,
                error: None,
            })
            .await
            .unwrap();
        conn.write(json!({
            "type": "history", "id": id, "session_id": SESSION,
            "messages": [], "provider_model": "reattached-model",
        }))
        .await;
        conn.write(json!({"type": "done", "id": id})).await;
        conn
    };
    let (result, mut conn) = timed(async { tokio::join!(harness.prompt(&session), daemon) }).await;
    result.expect("cancellation during reattach should complete normally");
    harness.expect_reattach_update().await;
    let response = timed(harness.next_output()).await;
    assert_eq!(response["result"]["stopReason"], "cancelled");
    let mut line = String::new();
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(50),
            conn.reader.read_line(&mut line),
        )
        .await
        .is_err(),
        "cancelled prompt reached the restored daemon: {line}"
    );

    let (result, ()) =
        timed(async { tokio::join!(harness.prompt(&session), conn.complete_prompt()) }).await;
    result.expect("cancellation must not poison the next prompt");
    let response = timed(harness.next_output()).await;
    assert_eq!(response["result"]["stopReason"], "end_turn");
}

/// The daemon keeps `supports_server_failover` per connection, so a
/// session reattached after a daemon restart must advertise it again or a
/// rate-limited account stops falling back to the pool (#2009).
#[tokio::test]
async fn reattached_session_keeps_server_account_failover() {
    let mut harness = Harness::new();
    let (session, first) = harness.session().await;
    drop(first);

    let daemon = async {
        let mut conn = FakeConn::accept(&harness.listener).await;
        let Request::Subscribe {
            id,
            supports_server_failover,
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
        conn.complete_prompt().await;
        supports_server_failover
    };
    let (result, supports_server_failover) =
        timed(async { tokio::join!(harness.prompt(&session), daemon) }).await;
    result.expect("prompt after a daemon restart should reattach and succeed");
    assert!(
        supports_server_failover,
        "reattached ACP sessions must keep delegating account failover to the daemon"
    );
    harness.expect_reattach_update().await;
}
