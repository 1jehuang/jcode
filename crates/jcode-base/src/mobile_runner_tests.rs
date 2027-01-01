use super::*;

#[test]
fn claim_request_preserves_legacy_bytes_after_hostname_release() {
    let client = reqwest::Client::new();
    for machine in ["", "laptop", "quoted\"\\\n雪"] {
        let source = machine.to_owned();
        let expected = serde_json::to_vec(&serde_json::json!({ "machine": source })).unwrap();
        let builder = claim_request(&client, "https://example.invalid/v1", "dummy-key", &source);
        drop(source);
        let request = builder.build().unwrap();
        assert_eq!(request.method(), reqwest::Method::POST);
        assert_eq!(request.url().path(), "/v1/mobile/commands/claim");
        assert_eq!(request.headers()["authorization"], "Bearer dummy-key");
        assert_eq!(request.headers()["content-type"], "application/json");
        assert_eq!(request.timeout(), Some(&Duration::from_secs(30)));
        assert_eq!(request.body().unwrap().as_bytes().unwrap(), expected);
    }
}

#[test]
fn completion_request_preserves_legacy_wire_contract() {
    let client = reqwest::Client::new();
    for outcome in [
        Ok(String::new()),
        Ok("session \"quoted\"\\\n雪".to_owned()),
        Err(anyhow::anyhow!("root \"quoted\"\\\n雪").context("outer context")),
    ] {
        let legacy = match &outcome {
            Ok(session) => serde_json::json!({ "status": "done", "session_id": session }),
            Err(err) => serde_json::json!({ "status": "failed", "error": format!("{err:#}") }),
        };
        let expected = serde_json::to_vec(&legacy).unwrap();
        let request = completion_request(
            &client,
            "https://example.invalid/v1",
            "dummy-key",
            "command-123",
            &outcome,
            None,
        )
        .build()
        .unwrap();
        drop(outcome);
        assert_eq!(request.method(), reqwest::Method::POST);
        assert_eq!(
            request.url().as_str(),
            "https://example.invalid/v1/mobile/commands/command-123/complete"
        );
        assert_eq!(request.headers()["authorization"], "Bearer dummy-key");
        assert_eq!(request.headers()["content-type"], "application/json");
        assert_eq!(request.timeout(), Some(&Duration::from_secs(30)));
        assert_eq!(request.body().unwrap().as_bytes().unwrap(), expected);
    }
}

#[test]
fn attachment_wire_contract_validates_types_base64_and_total_budget() {
    use base64::Engine;
    let wire = |images| {
        serde_json::from_value::<MobileCommand>(serde_json::json!({
            "command_id":"photo", "kind":"message", "session_id":"local", "text":"", "images":images
        }))
        .unwrap()
    };
    let valid = serde_json::json!({"media_type":"image/png", "data":"aGk="});
    assert_eq!(
        wire(serde_json::json!([valid.clone()]))
            .validated_images()
            .unwrap(),
        vec![("image/png".into(), "aGk=".into())]
    );
    let mp4 = "AAAAGGZ0eXBpc29tAAAAAGlzb21tcDQy";
    let mov = "AAAAGGZ0eXBxdCAgAAAAAHF0ICBxdCAg";
    let webm = serde_json::json!({"media_type":"video/webm", "data":"GkXfow=="});
    let mixed = wire(serde_json::json!([
        valid, {"media_type":"video/mp4", "data":mp4}, webm,
        {"media_type":"video/quicktime", "data":mov}
    ]));
    assert_eq!(
        mixed.validated_images().unwrap(),
        vec![
            ("image/png".into(), "aGk=".into()),
            ("video/mp4".into(), mp4.into()),
            ("video/webm".into(), "GkXfow==".into()),
            ("video/quicktime".into(), mov.into()),
        ]
    );
    for image in [
        serde_json::json!({"media_type":"video/webm", "data":mp4}),
        serde_json::json!({"media_type":"video/mp4", "data":"aGk="}),
        serde_json::json!({"media_type":"video/quicktime", "data":"invalid!"}),
        serde_json::json!({"media_type":"video/unknown", "data":mp4}),
        serde_json::json!({"media_type":"image/svg+xml", "data":"aGk="}),
        serde_json::json!({"media_type":"image/png", "data":""}),
        serde_json::json!({"media_type":"image/png", "data":"aGk"}),
        serde_json::json!({"media_type":"image/png", "data":"aGl="}),
        serde_json::json!({"media_type":"image/png", "data":"a Gk="}),
    ] {
        assert!(wire(serde_json::json!([image])).validated_images().is_err());
    }
    assert!(
        wire(serde_json::json!(vec![valid; 5]))
            .validated_images()
            .is_err()
    );
    let full = base64::engine::general_purpose::STANDARD.encode(vec![0u8; 1024 * 1024]);
    let image = serde_json::json!({"media_type":"image/jpeg", "data":full});
    assert!(
        wire(serde_json::json!([image.clone()]))
            .validated_images()
            .is_ok()
    );
    assert!(
        wire(serde_json::json!([image, webm]))
            .validated_images()
            .is_err()
    );
    assert!(
        wire(serde_json::json!([image, {"media_type":"image/gif", "data":"aGk="}]))
            .validated_images()
            .is_err()
    );
}

#[test]
fn queue_wait_uses_server_timestamps_and_accepts_legacy_commands() {
    let legacy = serde_json::json!({
        "command_id": "fixture", "kind": "create", "text": "test"
    });
    let command: MobileCommand = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(command.queue_wait_ms(), None);
    for (created, claimed, expected) in [
        (
            "2026-11-08T09:00:00Z",
            "2026-11-08T09:00:04.750Z",
            Some(4750),
        ),
        ("2026-11-08T01:00:00-08:00", "2026-11-08T09:00:00Z", Some(0)),
        ("2026-11-08T09:00:00.0005Z", "2026-11-08T09:00:00Z", None),
        ("invalid", "2026-11-08T09:00:00Z", None),
        ("2026-11-08T09:00:00Z", "invalid", None),
    ] {
        let mut wire = legacy.clone();
        wire["created_at"] = created.into();
        wire["claimed_at"] = claimed.into();
        let command: MobileCommand = serde_json::from_value(wire).unwrap();
        assert_eq!(command.queue_wait_ms(), expected);
    }
}

#[test]
fn stage_timing_uses_content_free_shared_report_fields() {
    for stage in ["claim", "transfer", "turn", "sync", "complete", "pollwait"] {
        let mut timing = StageTimer::new(stage);
        assert_eq!(
            timing.record(17),
            format!(
                "[CLOUD_TIMING] operation=mobile_runner stage={stage} outcome=error_or_cancelled duration_ms=17"
            )
        );
        for outcome in ["ok", "error"] {
            timing.outcome = outcome;
            let record = timing.record(23);
            assert_eq!(
                record,
                format!(
                    "[CLOUD_TIMING] operation=mobile_runner stage={stage} outcome={outcome} duration_ms=23"
                )
            );
            // These are exactly the fixed-label fields consumed by cloud_latency_report.
            assert_eq!(record.split_whitespace().count(), 5);
            assert!(!record.contains("elapsed_ms="));
        }
    }
}

#[tokio::test]
async fn timed_stage_preserves_success_and_error_results() {
    assert_eq!(timed_stage("claim", async { Ok(7) }).await.unwrap(), 7);
    let error = timed_stage::<()>("claim", async { anyhow::bail!("synthetic failure") })
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "synthetic failure");
}

async fn transcript_server(
    pages: Vec<serde_json::Value>,
) -> (String, tokio::task::JoinHandle<Vec<String>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let mut requests = Vec::new();
        for page in pages {
            let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut request = Vec::new();
            loop {
                let mut byte = [0];
                socket.read_exact(&mut byte).await.unwrap();
                request.push(byte[0]);
                if request.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            requests.push(String::from_utf8(request).unwrap());
            let body = page.to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
        requests
    });
    (base, task)
}

fn page(messages: serde_json::Value, more: bool) -> serde_json::Value {
    serde_json::json!({"session": {"session_id":"local-1", "source":"local"}, "messages":messages, "more":more})
}

#[tokio::test]
async fn claim_preserves_server_queue_age_without_logging_command_content() {
    let (base, server) = transcript_server(vec![serde_json::json!({
        "command": {"command_id":"fixture", "kind":"create", "text":"private fixture",
            "created_at":"2026-11-08T09:00:00Z", "claimed_at":"2026-11-08T09:00:04.750Z"}
    })])
    .await;
    let command = claim(&reqwest::Client::new(), &base, "fixture-key")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(command.queue_wait_ms(), Some(4750));
    assert_eq!(command.text, "private fixture");
    let requests = server.await.unwrap();
    assert!(requests[0].starts_with("POST /mobile/commands/claim "));
    assert!(
        requests[0]
            .to_ascii_lowercase()
            .contains("authorization: bearer fixture-key\r\n")
    );
}

#[tokio::test]
async fn fetches_all_pages_with_account_auth_and_sparse_sequences() {
    let (base, server) = transcript_server(vec![
        page(
            serde_json::json!([{"seq":0,"role":"user","text":"hi"}]),
            true,
        ),
        page(
            serde_json::json!([{"seq":7,"role":"assistant","text":"hello"}]),
            false,
        ),
    ])
    .await;
    let (metadata, messages) =
        fetch_local_transcript(&reqwest::Client::new(), &base, "account-test", "local-1")
            .await
            .unwrap();
    assert_eq!(metadata.source, "local");
    assert_eq!(
        messages.iter().map(|m| m.seq).collect::<Vec<_>>(),
        vec![0, 7]
    );
    let requests = server.await.unwrap();
    assert!(requests[0].starts_with("GET /mobile/sessions/local-1?after_seq=-1 "));
    assert!(requests[1].starts_with("GET /mobile/sessions/local-1?after_seq=0 "));
    assert!(requests.iter().all(|r| {
        r.to_ascii_lowercase()
            .contains("authorization: bearer account-test\r\n")
    }));
}

#[tokio::test]
async fn rejects_non_advancing_pages_and_wrong_sessions() {
    for bad_page in [
        page(serde_json::json!([]), true),
        page(
            serde_json::json!([{"seq":0,"role":"user","text":"duplicate"}]),
            false,
        ),
        serde_json::json!({"session":{"session_id":"other", "source":"local"}, "messages":[], "more":false}),
    ] {
        let (base, server) = transcript_server(vec![
            page(
                serde_json::json!([{"seq":0,"role":"user","text":"first"}]),
                true,
            ),
            bad_page,
        ])
        .await;
        assert!(
            fetch_local_transcript(&reqwest::Client::new(), &base, "key", "local-1")
                .await
                .is_err()
        );
        server.await.unwrap();
    }
    assert!(
        fetch_local_transcript(
            &reqwest::Client::new(),
            "http://127.0.0.1:1",
            "key",
            "../escape"
        )
        .await
        .unwrap_err()
        .to_string()
        .contains("invalid transfer session id")
    );
}

#[test]
fn transferred_conversation_is_a_new_safe_cloud_fork() {
    use jcode_message_types::{ContentBlock, Role};
    let metadata = TransferMetadata {
        session_id: "local-source".into(),
        source: "local".into(),
        title: Some("Fix the tests".into()),
        host: Some("laptop".into()),
        cwd: Some("/home/local/project".into()),
    };
    let messages = ["user", "assistant", "tool", "system"]
        .into_iter()
        .enumerate()
        .map(|(seq, role)| TransferMessage {
            seq: seq as u64,
            role: role.into(),
            text: format!("old {role}"),
        })
        .collect();
    let session = transfer_session(
        &metadata,
        messages,
        std::path::Path::new("/cloud/workspaces"),
    )
    .unwrap();
    assert_ne!(session.id, metadata.session_id);
    assert_eq!(session.parent_id.as_deref(), Some("local-source"));
    assert_eq!(session.working_dir.as_deref(), Some("/cloud/workspaces"));
    assert_eq!(
        session.original_working_dir.as_deref(),
        Some("/home/local/project")
    );
    assert_eq!(session.title, metadata.title);
    assert!(session.provider_session_id.is_none());
    assert!(session.system_prompt.is_none());
    assert!(session.compaction.is_none());
    assert_eq!(session.messages.len(), 5);
    assert_eq!(session.messages[1].role, Role::Assistant);
    for message in &session.messages {
        assert!(
            message
                .content
                .iter()
                .all(|b| matches!(b, ContentBlock::Text { .. }))
        );
    }
    let ContentBlock::Text { text, .. } = &session.messages.last().unwrap().content[0] else {
        panic!()
    };
    assert!(text.starts_with("[Session transferred to Jcode Cloud]"));
    assert!(text.contains("NOT been transferred"));
    assert!(text.contains("/cloud/workspaces"));
    assert!(text.contains("original local session remains unchanged"));
}

#[test]
fn transfer_rejects_cloud_sources_and_unknown_roles() {
    let mut metadata = TransferMetadata {
        session_id: "s".into(),
        source: "cloud".into(),
        title: None,
        host: None,
        cwd: None,
    };
    assert!(transfer_session(&metadata, vec![], std::path::Path::new("/tmp")).is_err());
    metadata.source = "local".into();
    let messages = vec![TransferMessage {
        seq: 0,
        role: "developer".into(),
        text: "not trusted".into(),
    }];
    assert!(transfer_session(&metadata, messages, std::path::Path::new("/tmp")).is_err());
}

#[test]
fn parses_session_from_start_event() {
    assert_eq!(
        session_id_from_ndjson_line(r#"{"type":"start","session_id":"session_abc"}"#).as_deref(),
        Some("session_abc")
    );
    assert_eq!(session_id_from_ndjson_line("not json"), None);
    assert_eq!(session_id_from_ndjson_line(r#"{"type":"text"}"#), None);
}

#[test]
fn cloud_turns_force_serverless_and_translate_bootstrap_provider() {
    for args in [
        vec!["jcode", "--provider", "jcode", "--no-serverless", "serve"],
        vec!["jcode", "-p", "jcode", "--socket", "/tmp/local", "serve"],
    ] {
        let routed = cloud_turn_args(args.into_iter().map(String::from));
        assert_eq!(routed[0], "--serverless");
        assert_eq!(routed[2], "auto");
        assert!(
            !routed
                .iter()
                .any(|arg| arg == "--no-serverless" || arg == "--socket")
        );
    }
    assert_eq!(
        cloud_turn_args(["jcode", "--provider=jcode", "--model=x", "serve"].map(String::from)),
        vec!["--serverless", "--provider=auto", "--model=x"]
    );
}

#[test]
fn cloud_turns_keep_explicit_byok_provider_and_model() {
    assert_eq!(
        cloud_turn_args(
            [
                "jcode",
                "--provider",
                "openai",
                "-m",
                "future-model",
                "serve"
            ]
            .map(String::from)
        ),
        vec!["--serverless", "--provider", "openai", "-m", "future-model"]
    );
    assert_eq!(
        cloud_turn_args(["jcode", "serve"].map(String::from)),
        vec!["--serverless"]
    );
}

#[test]
fn forwards_provider_and_model_only() {
    let args = ["jcode", "--provider", "jcode", "--model=x", "serve", "-q"].map(String::from);
    assert_eq!(
        inherited_provider_args(args),
        vec!["--provider", "jcode", "--model=x"]
    );
}
