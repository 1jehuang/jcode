//! Exercises the actual stream entry point without touching user's state/socket.
use super::*;
use jcode_harness_api::{ApiRequest, ClientFrame};
use tokio::io::{AsyncWriteExt, BufReader};

#[tokio::test(flavor = "multi_thread")]
async fn stdio_stream_handshake_ping_and_eof_release_daemon_connection() {
    let root = std::env::temp_dir().join(format!(
        "jcode-stdio-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let socket = root.join("daemon.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let (client, bridge) = tokio::io::duplex(8192);
    let (bridge_read, bridge_write) = tokio::io::split(bridge);
    let task = tokio::spawn(run_bridge_stream(bridge_read, bridge_write, socket));
    let (read, mut write) = tokio::io::split(client);
    let mut read = BufReader::new(read);
    write_json_line(
        &mut write,
        &ClientFrame::new(
            1,
            ApiRequest::Hello {
                min_version: API_VERSION_MAJOR,
                max_version: API_VERSION_MAJOR,
                client: "stdio-test".into(),
                supports_inline_html: false,
                supports_tool_output_delta: false,
                supports_user_response: false,
            },
        ),
    )
    .await
    .unwrap();
    let mut line = String::new();
    read_frame(&mut read, &mut line).await.unwrap();
    let hello: ServerFrame = serde_json::from_str(&line).unwrap();
    assert_eq!(hello.reply_to, Some(1));
    assert!(matches!(hello.event, ApiEvent::HelloOk { .. }));
    let (mut daemon, _) = listener.accept().await.unwrap();
    write_json_line(&mut write, &ClientFrame::new(2, ApiRequest::Ping))
        .await
        .unwrap();
    read_frame(&mut read, &mut line).await.unwrap();
    let pong: ServerFrame = serde_json::from_str(&line).unwrap();
    assert_eq!(pong.reply_to, Some(2));
    assert!(matches!(pong.event, ApiEvent::Pong));
    write.shutdown().await.unwrap();
    task.await.unwrap().unwrap();
    let mut buffer = [0; 1];
    assert_eq!(
        tokio::io::AsyncReadExt::read(&mut daemon, &mut buffer)
            .await
            .unwrap(),
        0
    );
    drop(listener);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn stdio_stream_rejects_bad_hello_without_dialing_daemon() {
    let (mut client, bridge) = tokio::io::duplex(8192);
    let (read, write) = tokio::io::split(bridge);
    let task = tokio::spawn(run_bridge_stream(
        read,
        write,
        PathBuf::from("/nonexistent-stdio-test.sock"),
    ));
    client.write_all(b"not JSON\n").await.unwrap();
    let mut reader = BufReader::new(client);
    let mut line = String::new();
    read_frame(&mut reader, &mut line).await.unwrap();
    let frame: ServerFrame = serde_json::from_str(&line).unwrap();
    assert!(matches!(
        frame.event,
        ApiEvent::Error {
            code: ErrorCode::InvalidRequest,
            ..
        }
    ));
    task.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn session_tools_negotiation_and_stream_translation() {
    use serde_json::json;
    for supported in [false, true] {
        let root = std::env::temp_dir().join(format!(
            "jcode-tools-{}-{}-{supported}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let socket = root.join("daemon.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let (client, bridge) = tokio::io::duplex(8192);
        let (bridge_read, bridge_write) = tokio::io::split(bridge);
        let task = tokio::spawn(run_bridge_stream(bridge_read, bridge_write, socket));
        let (read, mut write) = tokio::io::split(client);
        let mut read = BufReader::new(read);
        write_json_line(&mut write, &json!({"v":1,"id":1,"req":"hello","min_version":1,"max_version":1,"client":"tool-test","named_token_usage":supported})).await.unwrap();
        // Session transport is untouched by the disposable capability probe.
        let (daemon, _) = listener.accept().await.unwrap();
        let (probe, _) = listener.accept().await.unwrap();
        let mut probe = BufReader::new(probe);
        let mut line = String::new();
        read_frame(&mut probe, &mut line).await.unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&line).unwrap(),
            json!({"type":"ping","id":0})
        );
        let mut pong = json!({"type":"pong","id":0});
        if supported {
            pong["capabilities"] = json!(["session_tools"]);
        }
        write_json_line(probe.get_mut(), &pong).await.unwrap();
        drop(probe);
        read_frame(&mut read, &mut line).await.unwrap();
        let hello: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(
            hello["capabilities"]
                .as_array()
                .unwrap()
                .contains(&json!("session_tools")),
            supported
        );

        let (daemon_read, mut daemon_write) = daemon.into_split();
        let mut daemon_read = BufReader::new(daemon_read);
        write_json_line(
            &mut write,
            &json!({"v":1,"id":2,"req":"attach_session","session_id":"tool-fixture"}),
        )
        .await
        .unwrap();
        let mut state_id = Value::Null;
        for expected in ["subscribe", "state", "get_model_catalog"] {
            read_frame(&mut daemon_read, &mut line).await.unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["type"], expected);
            if expected == "state" {
                state_id = request["id"].clone();
            }
        }
        write_json_line(
            &mut daemon_write,
            &json!({"type":"state","id":state_id,"session_id":"tool-fixture"}),
        )
        .await
        .unwrap();
        read_frame(&mut read, &mut line).await.unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&line).unwrap()["ev"],
            "attached"
        );
        write_json_line(
            &mut write,
            &json!({"v":1,"id":3,"req":"list_tools","session_id":"tool-fixture"}),
        )
        .await
        .unwrap();
        if supported {
            read_frame(&mut daemon_read, &mut line).await.unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["type"], "list_tools");
            write_json_line(
                &mut daemon_write,
                &json!({"type":"tools","id":request["id"],"tools":[]}),
            )
            .await
            .unwrap();
        }
        // Attachment also emits unsolicited session/model snapshots. Await
        // the correlated reply rather than assuming the next frame is it.
        let reply: Value = loop {
            read_frame(&mut read, &mut line).await.unwrap();
            let frame: Value = serde_json::from_str(&line).unwrap();
            if frame["reply_to"] == 3 {
                break frame;
            }
        };
        assert_eq!(reply["reply_to"], 3);
        assert_eq!(reply["ev"], if supported { "tools" } else { "error" });
        if !supported {
            assert_eq!(reply["code"], "unknown_request");
        }
        assert!(
            hello["capabilities"]
                .as_array()
                .unwrap()
                .contains(&json!("named_token_usage"))
        );
        // These published golden transcripts are consumed by downstream decoder tests.
        let fixture = if supported {
            include_str!("../../../docs/fixtures/bridge-v1/named.ndjson")
        } else {
            include_str!("../../../docs/fixtures/bridge-v1/legacy.ndjson")
        };
        let mut frames = fixture
            .lines()
            .map(|s| serde_json::from_str::<Value>(s).unwrap());
        write_json_line(&mut daemon_write, &json!({"type":"tool_done","id":"read-1","name":"read","output":"first line\nsecond line"})).await.unwrap();
        read_frame(&mut read, &mut line).await.unwrap();
        assert_eq!(
            Some(serde_json::from_str::<Value>(&line).unwrap()),
            frames.next()
        );
        write_json_line(
            &mut daemon_write,
            &json!({"type":"tokens","input":10,"output":3,"cache_read_input":2}),
        )
        .await
        .unwrap();
        read_frame(&mut read, &mut line).await.unwrap();
        let wire: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(Some(&wire), frames.next().as_ref());
        assert!(frames.next().is_none());
        let (input, output, absent) = if supported {
            ("input_tokens", "output_tokens", "output")
        } else {
            ("input", "output", "output_tokens")
        };
        assert_eq!(wire[input], 10);
        assert_eq!(wire[output], 3);
        assert!(wire.get(absent).is_none());
        let decoded: ServerFrame = serde_json::from_value(wire).unwrap();
        assert!(matches!(
            decoded.event,
            ApiEvent::TokenUsage {
                input: 10,
                output: 3,
                prompt_tokens: None,
                cache_read_input: Some(2),
                pricing: None,
                ..
            }
        ));
        // Preserve the breakdown and exact daemon receipt in both naming modes.
        let snapshot = jcode_base::protocol::ServerEvent::TokenUsage {
            response_only: false,
            input: 10,
            output: 3,
            prompt_tokens: Some(54),
            cache_read_input: Some(2),
            cache_creation_input: Some(42),
            pricing: Some(jcode_base::protocol::UsagePricingStatus::Metered { nanos: u64::MAX }),
            cache_write_ttls: Some(jcode_base::message::CacheWriteTtls {
                five_minutes: 12,
                one_hour: 30,
            }),
            effective_budget: None,
        };
        write_json_line(&mut daemon_write, &snapshot).await.unwrap();
        read_frame(&mut read, &mut line).await.unwrap();
        let wire: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(wire[input], 10);
        assert_eq!(wire[output], 3);
        assert_eq!(wire["prompt_tokens"], 54);
        assert_eq!(wire["cache_creation_input"], 42);
        assert_eq!(
            wire["cache_write_ttls"],
            json!({"five_minutes":12,"one_hour":30})
        );
        assert_eq!(
            wire["pricing"],
            json!({"status":"metered","nanos":"18446744073709551615"})
        );
        let decoded: ServerFrame = serde_json::from_value(wire).unwrap();
        assert!(matches!(
            decoded.event,
            ApiEvent::TokenUsage {
                prompt_tokens: Some(54),
                pricing: Some(jcode_harness_api::UsagePricingStatus::Metered { nanos: u64::MAX }),
                ..
            }
        ));
        // A local rejection must not poison the old daemon session transport.
        write_json_line(&mut write, &json!({"v":1,"id":4,"req":"ping"}))
            .await
            .unwrap();
        read_frame(&mut daemon_read, &mut line).await.unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(request["type"], "ping");
        write_json_line(
            &mut daemon_write,
            &json!({"type":"pong","id":request["id"]}),
        )
        .await
        .unwrap();
        read_frame(&mut read, &mut line).await.unwrap();
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap()["ev"], "pong");
        write.shutdown().await.unwrap();
        task.await.unwrap().unwrap();
        drop(listener);
        std::fs::remove_dir_all(root).unwrap();
    }
}
