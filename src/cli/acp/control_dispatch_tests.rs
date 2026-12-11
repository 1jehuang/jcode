// Purpose: Check ACP error codes and prompt cleanup through the real request dispatcher.
use super::*;

async fn read_json(reader: &mut (impl tokio::io::AsyncBufRead + Unpin)) -> Value {
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).await.unwrap() > 0);
        serde_json::from_str(&line).unwrap()
    })
    .await
    .expect("ACP response timeout")
}

async fn reply(reader: &mut (impl tokio::io::AsyncBufRead + Unpin), id: u64) -> Value {
    loop {
        let value = read_json(reader).await;
        if value["id"] == id {
            return value;
        }
    }
}

fn request(id: u64, method: &str, params: Value) -> JsonRpcMessage {
    JsonRpcMessage::parse(
        &json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}).to_string(),
    )
    .unwrap()
}

#[tokio::test]
#[expect(
    clippy::await_holding_lock,
    reason = "private home is held for each dispatch"
)]
async fn dispatch_busy_and_provider_errors_are_not_auth_required() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
    for outcome in ["success", "error", "cancelled"] {
        let (output, input) = tokio::io::duplex(64 * 1024);
        let mut output = BufReader::new(output);
        let mut runtime = AcpRuntime::new(AcpProfile::Standard, ProviderChoice::Claude, None, None);
        runtime.stdout = Arc::new(Mutex::new(Box::new(input)));
        let (client, peer) = crate::transport::stream_pair().unwrap();
        let (reader, writer) = client.into_split();
        let session = Arc::new(
            DaemonSession::new("session".into(), reader, writer, 1)
                .with_working_dir(home.path().to_path_buf()),
        );
        runtime
            .sessions
            .lock()
            .await
            .insert("session".into(), session.clone());
        let prompt = || json!({"sessionId":"session", "prompt":[{"type":"text", "text":"hello"}]});
        runtime
            .handle_message(request(1, "session/prompt", prompt()))
            .await
            .unwrap();
        let (peer_reader, mut peer_writer) = peer.into_split();
        let mut peer_reader = BufReader::new(peer_reader);
        let sent = read_json(&mut peer_reader).await;
        assert_eq!(sent["type"], "message");
        let prompt_id = sent["id"].as_u64().unwrap();
        for (id, method, params) in [
            (2, "session/prompt", prompt()),
            (
                3,
                "session/set_config_option",
                json!({"sessionId":"session", "configId":CONFIG_ID_EFFORT, "value":"high"}),
            ),
        ] {
            runtime
                .handle_message(request(id, method, params))
                .await
                .unwrap();
            assert_eq!(
                reply(&mut output, id).await["error"]["code"],
                -32603,
                "busy must not request authentication"
            );
            assert!(session.prompt_running.load(Ordering::SeqCst));
        }
        if outcome == "cancelled" {
            runtime
                .handle_message(
                    JsonRpcMessage::parse(
                        &json!({
                            "jsonrpc":"2.0", "method":"session/cancel",
                            "params":{"sessionId":"session"}
                        })
                        .to_string(),
                    )
                    .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(read_json(&mut peer_reader).await["type"], "cancel");
        }
        let event = if outcome == "success" {
            json!({"type":"done", "id":prompt_id})
        } else {
            json!({"type":"error", "id":prompt_id, "message":"synthetic provider failure"})
        };
        peer_writer
            .write_all(format!("{event}\n").as_bytes())
            .await
            .unwrap();
        let result = reply(&mut output, 1).await;
        if outcome == "error" {
            assert_eq!(result["error"]["code"], -32603);
        } else {
            assert_eq!(
                result["result"]["stopReason"],
                if outcome == "cancelled" {
                    "cancelled"
                } else {
                    "end_turn"
                }
            );
        }
        assert!(!session.prompt_running.load(Ordering::SeqCst));
        assert!(!session.cancel_requested.load(Ordering::SeqCst));
        assert!(session.active_prompt_id.lock().await.is_none());

        // The reply itself is the barrier: a config change may follow immediately.
        let (applied, ()) = tokio::join!(
            runtime.handle_message(request(
                5,
                "session/set_config_option",
                json!({"sessionId":"session", "configId":CONFIG_ID_EFFORT, "value":"high"})
            )),
            async {
                let request = read_json(&mut peer_reader).await;
                assert_eq!(request["type"], "set_reasoning_effort");
                let event = json!({"type":"reasoning_effort_changed", "id":request["id"], "effort":"high", "model":null, "error":null});
                peer_writer
                    .write_all(format!("{event}\n").as_bytes())
                    .await
                    .unwrap();
            }
        );
        applied.unwrap();
        assert!(reply(&mut output, 5).await.get("result").is_some());
        runtime
            .handle_message(request(6, "session/prompt", prompt()))
            .await
            .unwrap();
        let sent = read_json(&mut peer_reader).await;
        assert_eq!(sent["type"], "message");
        let done = json!({"type":"done", "id":sent["id"]});
        peer_writer
            .write_all(format!("{done}\n").as_bytes())
            .await
            .unwrap();
        assert_eq!(
            reply(&mut output, 6).await["result"]["stopReason"],
            "end_turn"
        );
    }
}
