use super::*;

#[test]
fn parallel_tools_finish_once_only_on_complete_streams() {
    let _lock = jcode_base::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
    let provider = make_test_provider(vec![]);
    let calls = [
        serde_json::json!({"choices":[{"delta":{"tool_calls":[
            {"index":0,"id":"a","function":{"name":"first","arguments":"{"}},
            {"index":1,"id":"b","function":{"name":"second","arguments":"{}"}}
        ]}}]}),
        serde_json::json!({"choices":[{"delta":{"tool_calls":[
            {"index":0,"id":"a","function":{"arguments":"}"}}
        ]}}]}),
    ]
    .map(|frame| format!("data: {frame}\n\n"))
    .concat();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            for ending in [
                "",
                "data: {\"choices\":[{\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n",
            ] {
                let response = http::Response::new(format!("{calls}{ending}"));
                let (tx, mut rx) = mpsc::channel(32);
                let result = provider
                    .process_sse_stream(response.into(), tx, "fixture")
                    .await;
                let mut events = Vec::new();
                while let Some(event) = rx.recv().await {
                    events.push(event.unwrap());
                }
                if ending.is_empty() {
                    assert!(result.unwrap_err().to_string().contains("premature EOF"));
                    assert_eq!(events.len(), 5);
                    continue;
                }
                result.unwrap();
                assert_eq!(
                    serde_json::json!(events),
                    serde_json::json!([
                        {"ToolUseStart":{"id":"a","name":"first"}},
                        {"ToolInputDeltaFor":{"id":"a","delta":"{"}},
                        {"ToolUseStart":{"id":"b","name":"second"}},
                        {"ToolInputDeltaFor":{"id":"b","delta":"{}"}},
                        {"ToolInputDeltaFor":{"id":"a","delta":"}"}},
                        {"ToolUseEndFor":{"id":"a"}},
                        {"ToolUseEndFor":{"id":"b"}},
                        {"MessageEnd":{"stop_reason":"tool_use"}}
                    ])
                );
            }
        });
}

#[test]
fn null_tool_arguments_are_ignored_before_an_idless_fragment() {
    let _lock = jcode_base::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
    let provider = make_test_provider(vec![]);
    let mut body = [
        serde_json::json!({"index":1,"id":"a","function":{"name":"first","arguments":null}}),
        serde_json::json!({"index":1,"function":{"arguments":"{}"}}),
    ]
    .map(|call| {
        let frame = serde_json::json!({"choices":[{"delta":{"tool_calls":[call]}}]});
        format!("data: {frame}\n\n")
    })
    .concat();
    body.push_str("data: [DONE]\n\n");
    let (tx, mut rx) = mpsc::channel(8);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(provider.process_sse_stream(http::Response::new(body).into(), tx, "fixture"))
        .unwrap();
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event.unwrap());
    }
    assert_eq!(
        serde_json::json!(events),
        serde_json::json!([
            {"ToolUseStart":{"id":"a","name":"first"}},
            {"ToolInputDeltaFor":{"id":"a","delta":"{}"}},
            {"ToolUseEndFor":{"id":"a"}},
            {"MessageEnd":{"stop_reason":null}}
        ])
    );
}

#[test]
fn conflicting_tool_id_before_eof_does_not_finish_a_tool() {
    let _lock = jcode_base::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
    let provider = make_test_provider(vec![]);
    let body = ["a", "b"]
        .map(|id| {
            let frame = serde_json::json!({"choices":[{"delta":{"tool_calls":[
                {"index":0,"id":id,"function":{"name":"first","arguments":"{}"}}
            ]}}]});
            format!("data: {frame}\n\n")
        })
        .concat();
    let (tx, mut rx) = mpsc::channel(16);
    let response = http::Response::new(body);
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(provider.process_sse_stream(response.into(), tx, "fixture"));
    while let Ok(event) = rx.try_recv() {
        assert!(!matches!(event.unwrap(), StreamEvent::ToolUseEndFor { .. }));
    }
    assert!(result.unwrap_err().to_string().contains("conflicting tool"));
}

#[test]
fn structured_sse_errors_preserve_recovery_and_model_guidance() {
    let _lock = jcode_base::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
    let provider = make_test_provider(vec![]);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for (data, expected) in [
        (
            r#"{"error":{"code":"model_not_found"}}"#,
            "/refresh-model-list",
        ),
        (
            r#"{"error":{"code":"model_not_found","cause":"hosted turn explicitly cancelled"}}"#,
            "Copilot API error: hosted turn explicitly cancelled",
        ),
        ("plain failure", "plain failure"),
    ] {
        let response = http::Response::new(format!("event: error\ndata: {data}\n\n"));
        let (tx, _rx) = mpsc::channel(4);
        let err = runtime
            .block_on(provider.process_sse_stream(response.into(), tx, "fixture"))
            .unwrap_err();
        assert!(err.to_string().contains(expected), "{err}");
    }
}

#[test]
fn terminal_auth_response_neither_refreshes_nor_retries() {
    use reqwest::StatusCode;
    let body = "hosted turn explicitly cancelled: 503 service unavailable";
    for status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN] {
        assert!(CopilotApiProvider::should_refresh_bearer(status, "expired"));
        assert!(!CopilotApiProvider::should_refresh_bearer(status, body));
    }
    assert!(!is_retryable_error(body));
    assert!(is_retryable_error("503 service unavailable"));
}

// Drive the real request loop over a private socket. Keep incomplete responses
// open until the loop exits so that EOF cannot mask a stalled cancellation.
async fn stream_case(responses: bool, reply: &str, cancel: bool) {
    use jcode_provider_core::recovery::{TurnStop, turn_stop};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let mut provider = make_test_provider(Vec::new());
    provider.client = reqwest::Client::builder().no_proxy().build().unwrap();
    *provider.bearer_token.write().await = Some(copilot_auth::CopilotApiToken {
        token: "fixture".into(),
        expires_at: i64::MAX,
    });
    let (tx, mut rx) = mpsc::channel(16);
    let payload = serde_json::json!({"model": "fixture"});
    let request = provider.stream_request(&base, payload.clone(), responses, true, tx);
    let observe = async {
        let mut socket = BufReader::new(listener.accept().await.unwrap().0);
        let mut line = String::new();
        socket.read_line(&mut line).await.unwrap();
        assert!(line.starts_with(&format!("POST /{} ", copilot_api_path(responses))));
        loop {
            line.clear();
            assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
        }
        let mut body = vec![0; payload.to_string().len()];
        socket.read_exact(&mut body).await.unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), payload);
        socket.get_mut().write_all(reply.as_bytes()).await.unwrap();
        if cancel {
            if reply.starts_with("HTTP/1.1 200") {
                assert!(matches!(
                    rx.recv().await,
                    Some(Ok(StreamEvent::ConnectionType { .. }))
                ));
            }
            drop(rx);
        } else {
            let mut stops = Vec::new();
            while let Some(item) = rx.recv().await {
                match item {
                    Ok(StreamEvent::ConnectionType { .. } | StreamEvent::ServingRoute { .. }) => (),
                    Ok(StreamEvent::Error {
                        message,
                        retry_after_secs: None,
                    }) => stops.push(turn_stop(&message)),
                    Err(err) => stops.push(turn_stop(&err.to_string())),
                    other => panic!("unexpected replay, output or completion: {other:?}"),
                }
            }
            assert_eq!(stops, [Some(TurnStop::Unknown)]);
        }
        socket
    };
    let (_, _held_open) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(request, observe)
    })
    .await
    .expect("Copilot loop waited for EOF or another request");
    assert_eq!(
        provider.bearer_token.read().await.as_ref().unwrap().token,
        "fixture"
    );
}

#[tokio::test]
async fn nested_stop_ends_both_copilot_streams_and_prevents_auth_refresh() {
    let body = r#"{"type":"error","error":{"message":"503 overloaded","retry_after":1,"details":[{"cause":"tool outcome unknown\u003a missing receipt"}]}}"#;
    let auth = format!(
        "HTTP/1.1 401 Unauthorized\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream_case(false, &auth, false).await;
    let sse = format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\ndata: {body}\n\n");
    for responses in [false, true] {
        stream_case(responses, &sse, false).await;
    }
}

#[tokio::test]
async fn consumer_drop_stops_copilot_before_headers_and_during_sse() {
    stream_case(false, "", true).await;
    for responses in [false, true] {
        stream_case(
            responses,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n",
            true,
        )
        .await;
    }
}

#[test]
fn forced_refresh_with_pinned_model_reports_failure_and_keeps_cache() {
    let _lock = jcode_base::storage::lock_test_env();
    let previous = jcode_env::var_os("JCODE_COPILOT_MODEL");
    // SAFETY: all environment-mutating provider tests use lock_test_env.
    jcode_env::set_var("JCODE_COPILOT_MODEL", "pinned-model");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let result = runtime.block_on(async {
        let mut provider = make_test_provider(vec!["cached-model".into()]);
        provider.set_model("pinned-model").unwrap();
        // No request can leave the machine. Discovery fails through this
        // closed local proxy instead of using real credentials or the network.
        provider.client = reqwest::Client::builder()
            .proxy(reqwest::Proxy::all("http://127.0.0.1:1").unwrap())
            .timeout(std::time::Duration::from_millis(500))
            .build()
            .unwrap();
        *provider.bearer_token.write().await = Some(copilot_auth::CopilotApiToken {
            token: "synthetic-test-token".into(),
            expires_at: Utc::now().timestamp() + 3600,
        });
        let result = provider.refresh_model_catalog().await;
        assert_eq!(provider.model(), "pinned-model");
        assert_eq!(provider.available_models_display(), vec!["cached-model"]);
        result
    });
    match previous {
        Some(value) => jcode_env::set_var("JCODE_COPILOT_MODEL", value),
        None => jcode_env::remove_var("JCODE_COPILOT_MODEL"),
    }
    assert!(
        result.is_err(),
        "pinned models and startup grace must not skip forced discovery"
    );
}

fn make_test_provider(fetched: Vec<String>) -> CopilotApiProvider {
    CopilotApiProvider {
        client: jcode_base::provider::shared_http_client(),
        api_base: copilot_auth::COPILOT_API_BASE.to_owned(),
        selection: Arc::new(RwLock::new(ModelSelection::Automatic)),
        github_token: "test-token".to_string(),
        bearer_token: Arc::new(tokio::sync::RwLock::new(None)),
        catalog: Arc::new(RwLock::new(
            ModelCatalog::from_cache(fetched).unwrap_or_default(),
        )),
        session_id: "test-session".to_string(),
        machine_id: "test-machine".to_string(),
        init_ready: Arc::new(tokio::sync::Notify::new()),
        init_done: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        premium_mode: Arc::new(std::sync::atomic::AtomicU8::new(0)),
        user_turn_count: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        reasoning_effort: Arc::new(RwLock::new(None)),
        model_efforts: Arc::new(RwLock::new(Default::default())),
        created_at: std::time::Instant::now(),
    }
}

#[test]
fn available_models_display_returns_fetched_when_populated() {
    let fetched = vec![
        "claude-opus-99.7".to_string(),
        "claude-sonnet-4.6".to_string(),
        "gpt-5.3-codex".to_string(),
        "gemini-3-pro-preview".to_string(),
    ];
    let provider = make_test_provider(fetched.clone());
    let display = provider.available_models_display();
    assert_eq!(display, fetched);
}

#[test]
fn available_models_display_returns_fallback_when_empty() {
    let provider = make_test_provider(Vec::new());
    let display = provider.available_models_display();
    let expected: Vec<String> = FALLBACK_MODELS.iter().map(|m| m.to_string()).collect();
    assert_eq!(display, expected);
}

#[test]
fn available_models_static_always_returns_fallback() {
    let fetched = vec!["claude-opus-4.6".to_string(), "gpt-5.3-codex".to_string()];
    let provider = make_test_provider(fetched);
    let static_models = provider.available_models();
    let expected: Vec<&str> = FALLBACK_MODELS.to_vec();
    assert_eq!(static_models, expected);
}

#[test]
fn set_model_accepts_future_ids_and_rejects_retired_pins_without_switching() {
    let provider = make_test_provider(Vec::new());
    provider.set_model("copilot:some-new-model-2099").unwrap();
    for id in [
        "copilot:claude-opus-4.6",
        "claude-opus-4-6",
        "claude-opus-4.6-fast",
    ] {
        let message = provider.set_model(id).unwrap_err().to_string();
        assert!(message.contains("model_deprecated") && message.contains("/model"));
        assert_eq!(provider.model(), "some-new-model-2099");
    }
}

#[test]
fn set_model_rejects_empty() {
    let provider = make_test_provider(Vec::new());
    assert!(provider.set_model("").is_err());
    assert!(provider.set_model("   ").is_err());
}

#[test]
fn gpt5_copilot_models_use_max_completion_tokens() {
    assert_eq!(
        CopilotApiProvider::max_token_parameter_for_model("gpt-5.4"),
        "max_completion_tokens"
    );
    assert_eq!(
        CopilotApiProvider::max_token_parameter_for_model(" GPT-5.4-pro "),
        "max_completion_tokens"
    );
    assert_eq!(
        CopilotApiProvider::max_token_parameter_for_model("gpt-5.3-codex"),
        "max_completion_tokens"
    );
}

#[test]
fn non_gpt5_copilot_models_keep_max_tokens() {
    assert_eq!(
        CopilotApiProvider::max_token_parameter_for_model("claude-sonnet-4.6"),
        "max_tokens"
    );
    assert_eq!(
        CopilotApiProvider::max_token_parameter_for_model("gemini-3-pro-preview"),
        "max_tokens"
    );
    assert_eq!(
        CopilotApiProvider::max_token_parameter_for_model("gpt-4.1"),
        "max_tokens"
    );
}

#[test]
fn only_gpt_5_6_family_uses_responses_api() {
    assert!(copilot_model_uses_responses_api("gpt-5.6-terra"));
    assert!(copilot_model_uses_responses_api("gpt-5.6-sol"));
    assert!(copilot_model_uses_responses_api("gpt-5.6-luna"));
    assert!(!copilot_model_uses_responses_api("gpt-5.4"));
    assert!(!copilot_model_uses_responses_api("claude-sonnet-4.6"));
    assert_eq!(copilot_api_path(true), "responses");
    assert_eq!(copilot_api_path(false), "chat/completions");
}

#[test]
fn context_window_handles_dot_and_dash_names() {
    assert_eq!(
        jcode_base::provider::context_limit_for_model_with_provider(
            "claude-opus-4.6",
            Some("copilot")
        ),
        Some(200_000)
    );
    assert_eq!(
        jcode_base::provider::context_limit_for_model_with_provider(
            "claude-opus-4-6",
            Some("copilot")
        ),
        Some(200_000)
    );
    assert_eq!(
        jcode_base::provider::context_limit_for_model_with_provider(
            "claude-opus-4.6-fast",
            Some("copilot")
        ),
        Some(200_000)
    );
    assert_eq!(
        jcode_base::provider::context_limit_for_model_with_provider(
            "claude-sonnet-4.6",
            Some("copilot")
        ),
        Some(128_000)
    );
    assert_eq!(
        jcode_base::provider::context_limit_for_model_with_provider(
            "claude-sonnet-4-6",
            Some("copilot")
        ),
        Some(128_000)
    );
    assert_eq!(
        jcode_base::provider::context_limit_for_model_with_provider("gpt-5.4", Some("copilot")),
        Some(128_000)
    );
    assert_eq!(
        jcode_base::provider::context_limit_for_model_with_provider("gpt-5.4-pro", Some("copilot")),
        Some(128_000)
    );
    assert_eq!(
        jcode_base::provider::context_limit_for_model_with_provider(
            "gpt-5.3-codex",
            Some("copilot")
        ),
        Some(128_000)
    );
    assert_eq!(
        jcode_base::provider::context_limit_for_model_with_provider(
            "gemini-3-pro-preview",
            Some("copilot")
        ),
        Some(1_000_000)
    );
    assert_eq!(
        jcode_base::provider::context_limit_for_model_with_provider(
            "gemini-2.5-pro",
            Some("copilot")
        ),
        Some(1_000_000)
    );
    assert_eq!(
        jcode_base::provider::context_limit_for_model_with_provider(
            "unknown-model",
            Some("copilot")
        ),
        Some(128_000)
    );
}

#[test]
fn has_credentials_returns_bool() {
    let _ = CopilotApiProvider::has_credentials();
}

#[test]
fn fork_preserves_fetched_models() {
    let fetched = vec!["model-a".to_string(), "model-b".to_string()];
    let provider = make_test_provider(fetched.clone());
    let forked = provider.fork();
    assert_eq!(forked.available_models_display(), fetched);
}

fn make_msg(role: Role, blocks: Vec<ContentBlock>) -> ChatMessage {
    ChatMessage {
        role,
        content: blocks.into(),
        timestamp: None,
        tool_duration_ms: None,
    }
}

#[test]
fn build_messages_pairs_tool_use_with_tool_result() {
    let messages = vec![
        make_msg(
            Role::User,
            vec![ContentBlock::Text {
                text: "hello".into(),
                cache_control: None,
            }],
        ),
        make_msg(
            Role::Assistant,
            vec![
                ContentBlock::Text {
                    text: "let me check".into(),
                    cache_control: None,
                },
                ContentBlock::ToolUse {
                    id: "call_1".into(),
                    name: "bash".into(),
                    input: serde_json::json!({"command": "echo hi"}),
                    thought_signature: None,
                },
            ],
        ),
        make_msg(
            Role::User,
            vec![ContentBlock::ToolResult {
                tool_use_id: "call_1".into(),
                content: "hi\n".into(),
                is_error: None,
            }],
        ),
    ];

    let built = CopilotApiProvider::build_messages("system prompt", &messages);

    assert_eq!(built.len(), 4);
    assert_eq!(built[0]["role"], "system");
    assert_eq!(built[1]["role"], "user");
    assert_eq!(built[1]["content"], "hello");
    assert_eq!(built[2]["role"], "assistant");
    assert!(built[2]["tool_calls"].is_array());
    assert_eq!(built[2]["tool_calls"][0]["id"], "call_1");
    assert_eq!(built[3]["role"], "tool");
    assert_eq!(built[3]["tool_call_id"], "call_1");
    assert_eq!(built[3]["content"], "hi\n");
}

#[test]
fn build_messages_injects_missing_tool_output() {
    let messages = vec![
        make_msg(
            Role::User,
            vec![ContentBlock::Text {
                text: "go".into(),
                cache_control: None,
            }],
        ),
        make_msg(
            Role::Assistant,
            vec![ContentBlock::ToolUse {
                id: "call_orphan".into(),
                name: "bash".into(),
                input: serde_json::json!({"command": "crash"}),
                thought_signature: None,
            }],
        ),
    ];

    let built = CopilotApiProvider::build_messages("", &messages);

    assert_eq!(built.len(), 3);
    assert_eq!(built[1]["role"], "assistant");
    assert_eq!(built[2]["role"], "tool");
    assert_eq!(built[2]["tool_call_id"], "call_orphan");
    assert!(built[2]["content"].as_str().unwrap().contains("missing"));
}

#[test]
fn build_messages_handles_batch_multiple_tool_calls() {
    let messages = vec![
        make_msg(
            Role::User,
            vec![ContentBlock::Text {
                text: "do things".into(),
                cache_control: None,
            }],
        ),
        make_msg(
            Role::Assistant,
            vec![
                ContentBlock::ToolUse {
                    id: "call_a".into(),
                    name: "bash".into(),
                    input: serde_json::json!({"command": "a"}),
                    thought_signature: None,
                },
                ContentBlock::ToolUse {
                    id: "call_b".into(),
                    name: "bash".into(),
                    input: serde_json::json!({"command": "b"}),
                    thought_signature: None,
                },
                ContentBlock::ToolUse {
                    id: "call_c".into(),
                    name: "bash".into(),
                    input: serde_json::json!({"command": "c"}),
                    thought_signature: None,
                },
            ],
        ),
        make_msg(
            Role::User,
            vec![
                ContentBlock::ToolResult {
                    tool_use_id: "call_a".into(),
                    content: "result_a".into(),
                    is_error: None,
                },
                ContentBlock::ToolResult {
                    tool_use_id: "call_b".into(),
                    content: "result_b".into(),
                    is_error: None,
                },
                ContentBlock::ToolResult {
                    tool_use_id: "call_c".into(),
                    content: "result_c".into(),
                    is_error: None,
                },
            ],
        ),
    ];

    let built = CopilotApiProvider::build_messages("", &messages);

    assert_eq!(built[0]["role"], "user");
    assert_eq!(built[1]["role"], "assistant");
    let tc = built[1]["tool_calls"].as_array().unwrap();
    assert_eq!(tc.len(), 3);

    assert_eq!(built[2]["role"], "tool");
    assert_eq!(built[2]["tool_call_id"], "call_a");
    assert_eq!(built[2]["content"], "result_a");
    assert_eq!(built[3]["role"], "tool");
    assert_eq!(built[3]["tool_call_id"], "call_b");
    assert_eq!(built[3]["content"], "result_b");
    assert_eq!(built[4]["role"], "tool");
    assert_eq!(built[4]["tool_call_id"], "call_c");
    assert_eq!(built[4]["content"], "result_c");
}

#[test]
fn build_messages_skips_empty_user_text() {
    let messages = vec![
        make_msg(
            Role::Assistant,
            vec![ContentBlock::ToolUse {
                id: "call_1".into(),
                name: "read".into(),
                input: serde_json::json!({"file": "x"}),
                thought_signature: None,
            }],
        ),
        make_msg(
            Role::User,
            vec![ContentBlock::ToolResult {
                tool_use_id: "call_1".into(),
                content: "file content".into(),
                is_error: None,
            }],
        ),
    ];

    let built = CopilotApiProvider::build_messages("", &messages);

    assert_eq!(built.len(), 2);
    assert_eq!(built[0]["role"], "assistant");
    assert_eq!(built[1]["role"], "tool");
    assert_eq!(built[1]["content"], "file content");
}

#[test]
fn is_user_initiated_empty_messages() {
    let messages: Vec<ChatMessage> = vec![];
    assert!(CopilotApiProvider::is_user_initiated_raw(&messages));
}

#[test]
fn is_user_initiated_user_text_message() {
    let messages = vec![make_msg(
        Role::User,
        vec![ContentBlock::Text {
            text: "Hello".into(),
            cache_control: None,
        }],
    )];
    assert!(CopilotApiProvider::is_user_initiated_raw(&messages));
}

#[test]
fn is_user_initiated_tool_result_is_agent() {
    let messages = vec![
        make_msg(
            Role::User,
            vec![ContentBlock::Text {
                text: "Hello".into(),
                cache_control: None,
            }],
        ),
        make_msg(
            Role::Assistant,
            vec![ContentBlock::ToolUse {
                id: "call_1".into(),
                name: "file_read".into(),
                input: json!({}),
                thought_signature: None,
            }],
        ),
        make_msg(
            Role::User,
            vec![ContentBlock::ToolResult {
                tool_use_id: "call_1".into(),
                content: "file content".into(),
                is_error: None,
            }],
        ),
    ];
    assert!(!CopilotApiProvider::is_user_initiated_raw(&messages));
}

#[test]
fn is_user_initiated_assistant_last_is_user_initiated() {
    let messages = vec![
        make_msg(
            Role::User,
            vec![ContentBlock::Text {
                text: "Hello".into(),
                cache_control: None,
            }],
        ),
        make_msg(
            Role::Assistant,
            vec![ContentBlock::Text {
                text: "Hi there".into(),
                cache_control: None,
            }],
        ),
    ];
    assert!(CopilotApiProvider::is_user_initiated_raw(&messages));
}

#[test]
fn is_user_initiated_tool_result_with_memory_injection() {
    let messages = vec![
        make_msg(
            Role::User,
            vec![ContentBlock::Text {
                text: "Hello".into(),
                cache_control: None,
            }],
        ),
        make_msg(
            Role::Assistant,
            vec![ContentBlock::ToolUse {
                id: "call_1".into(),
                name: "bash".into(),
                input: json!({}),
                thought_signature: None,
            }],
        ),
        make_msg(
            Role::User,
            vec![ContentBlock::ToolResult {
                tool_use_id: "call_1".into(),
                content: "output".into(),
                is_error: None,
            }],
        ),
        make_msg(
            Role::User,
            vec![ContentBlock::Text {
                text: "<system-reminder>\nSome memory context\n</system-reminder>".into(),
                cache_control: None,
            }],
        ),
    ];
    assert!(!CopilotApiProvider::is_user_initiated_raw(&messages));
}

#[test]
fn is_user_initiated_user_text_after_tool_result_without_system_reminder() {
    let messages = vec![
        make_msg(
            Role::User,
            vec![ContentBlock::Text {
                text: "Hello".into(),
                cache_control: None,
            }],
        ),
        make_msg(
            Role::Assistant,
            vec![ContentBlock::ToolUse {
                id: "call_1".into(),
                name: "bash".into(),
                input: json!({}),
                thought_signature: None,
            }],
        ),
        make_msg(
            Role::User,
            vec![ContentBlock::ToolResult {
                tool_use_id: "call_1".into(),
                content: "output".into(),
                is_error: None,
            }],
        ),
        make_msg(
            Role::User,
            vec![ContentBlock::Text {
                text: "Now do something else".into(),
                cache_control: None,
            }],
        ),
    ];
    assert!(CopilotApiProvider::is_user_initiated_raw(&messages));
}

#[test]
fn is_user_initiated_multiple_memory_injections_after_tool_result() {
    let messages = vec![
        make_msg(
            Role::Assistant,
            vec![ContentBlock::ToolUse {
                id: "call_1".into(),
                name: "bash".into(),
                input: json!({}),
                thought_signature: None,
            }],
        ),
        make_msg(
            Role::User,
            vec![ContentBlock::ToolResult {
                tool_use_id: "call_1".into(),
                content: "output".into(),
                is_error: None,
            }],
        ),
        make_msg(
            Role::User,
            vec![ContentBlock::Text {
                text: "<system-reminder>\nMemory 1\n</system-reminder>".into(),
                cache_control: None,
            }],
        ),
        make_msg(
            Role::User,
            vec![ContentBlock::Text {
                text: "<system-reminder>\nMemory 2\n</system-reminder>".into(),
                cache_control: None,
            }],
        ),
    ];
    assert!(!CopilotApiProvider::is_user_initiated_raw(&messages));
}

#[test]
fn build_messages_sanitizes_tool_ids_with_dots() {
    let messages = vec![
        make_msg(
            Role::User,
            vec![ContentBlock::Text {
                text: "hello".into(),
                cache_control: None,
            }],
        ),
        make_msg(
            Role::Assistant,
            vec![ContentBlock::ToolUse {
                id: "chatcmpl-BF2xX.tool_call.0".into(),
                name: "bash".into(),
                input: serde_json::json!({"command": "echo hi"}),
                thought_signature: None,
            }],
        ),
        make_msg(
            Role::User,
            vec![ContentBlock::ToolResult {
                tool_use_id: "chatcmpl-BF2xX.tool_call.0".into(),
                content: "hi\n".into(),
                is_error: None,
            }],
        ),
    ];

    let built = CopilotApiProvider::build_messages("", &messages);

    let sanitized_id = "chatcmpl-BF2xX_tool_call_0";
    assert_eq!(built[1]["tool_calls"][0]["id"], sanitized_id);
    assert_eq!(built[2]["tool_call_id"], sanitized_id);
}

#[test]
fn build_messages_sanitizes_anthropic_style_ids() {
    let messages = vec![
        make_msg(
            Role::User,
            vec![ContentBlock::Text {
                text: "test".into(),
                cache_control: None,
            }],
        ),
        make_msg(
            Role::Assistant,
            vec![ContentBlock::ToolUse {
                id: "toolu_01XFDUDYJgAACzvnptvVer6u".into(),
                name: "read".into(),
                input: serde_json::json!({"file_path": "foo.rs"}),
                thought_signature: None,
            }],
        ),
        make_msg(
            Role::User,
            vec![ContentBlock::ToolResult {
                tool_use_id: "toolu_01XFDUDYJgAACzvnptvVer6u".into(),
                content: "file content".into(),
                is_error: None,
            }],
        ),
    ];

    let built = CopilotApiProvider::build_messages("", &messages);

    assert_eq!(
        built[1]["tool_calls"][0]["id"],
        "toolu_01XFDUDYJgAACzvnptvVer6u"
    );
    assert_eq!(built[2]["tool_call_id"], "toolu_01XFDUDYJgAACzvnptvVer6u");
}

#[test]
fn build_messages_sanitizes_missing_tool_output_ids() {
    let messages = vec![
        make_msg(
            Role::User,
            vec![ContentBlock::Text {
                text: "go".into(),
                cache_control: None,
            }],
        ),
        make_msg(
            Role::Assistant,
            vec![ContentBlock::ToolUse {
                id: "call.with.dots.orphan".into(),
                name: "bash".into(),
                input: serde_json::json!({"command": "crash"}),
                thought_signature: None,
            }],
        ),
    ];

    let built = CopilotApiProvider::build_messages("", &messages);

    assert_eq!(built[1]["tool_calls"][0]["id"], "call_with_dots_orphan");
    assert_eq!(built[2]["tool_call_id"], "call_with_dots_orphan");
}

fn sonnet5_provider() -> CopilotApiProvider {
    let provider = make_test_provider(vec![]);
    provider.set_model("claude-sonnet-5").unwrap();
    provider
}

#[test]
fn sonnet5_reasoning_effort_serialized_when_set() {
    let provider = sonnet5_provider();
    Provider::set_reasoning_effort(&provider, "high").unwrap();
    let mut body = serde_json::json!({"model": "claude-sonnet-5"});
    provider.add_reasoning_effort_parameter(&mut body, "claude-sonnet-5", false);
    assert_eq!(body["reasoning_effort"], "high");
    assert_eq!(
        Provider::reasoning_effort(&provider).as_deref(),
        Some("high")
    );
}

#[test]
fn sonnet5_reasoning_effort_absent_when_unset() {
    let provider = sonnet5_provider();
    let mut body = serde_json::json!({"model": "claude-sonnet-5"});
    provider.add_reasoning_effort_parameter(&mut body, "claude-sonnet-5", false);
    assert!(body.get("reasoning_effort").is_none());
    assert_eq!(Provider::reasoning_effort(&provider), None);
}

#[test]
fn sonnet5_rejects_invalid_efforts() {
    let provider = sonnet5_provider();
    for bad in ["none", "minimal", "banana", ""] {
        let err = Provider::set_reasoning_effort(&provider, bad).unwrap_err();
        assert!(
            err.to_string().contains("Unsupported reasoning effort"),
            "{bad}: {err}"
        );
    }
    assert_eq!(Provider::reasoning_effort(&provider), None);
}

#[test]
fn sonnet5_accepts_all_supported_efforts() {
    let provider = sonnet5_provider();
    for effort in ["low", "medium", "high", "xhigh", "max"] {
        Provider::set_reasoning_effort(&provider, effort).unwrap();
        assert_eq!(
            Provider::reasoning_effort(&provider).as_deref(),
            Some(effort)
        );
    }
    assert_eq!(
        Provider::available_efforts(&provider),
        vec!["low", "medium", "high", "xhigh", "max"]
    );
}

#[test]
fn non_sonnet_models_have_no_reasoning_effort() {
    let provider = make_test_provider(vec![]);
    provider.set_model("gpt-5.1-codex").unwrap();
    assert!(Provider::available_efforts(&provider).is_empty());
    let err = Provider::set_reasoning_effort(&provider, "high").unwrap_err();
    assert!(err.to_string().contains("not supported"));
    let mut body = serde_json::json!({"model": "gpt-5.1-codex"});
    provider.add_reasoning_effort_parameter(&mut body, "gpt-5.1-codex", false);
    assert!(body.get("reasoning_effort").is_none());
}

#[test]
fn effort_not_serialized_after_switching_away_from_sonnet5() {
    let provider = sonnet5_provider();
    Provider::set_reasoning_effort(&provider, "max").unwrap();
    provider.set_model("gpt-5.1-codex").unwrap();
    let mut body = serde_json::json!({"model": "gpt-5.1-codex"});
    provider.add_reasoning_effort_parameter(&mut body, "gpt-5.1-codex", false);
    assert!(body.get("reasoning_effort").is_none());
    assert_eq!(Provider::reasoning_effort(&provider), None);
}

#[test]
fn fork_preserves_reasoning_effort() {
    let provider = sonnet5_provider();
    Provider::set_reasoning_effort(&provider, "xhigh").unwrap();
    let forked = Provider::fork(&provider);
    assert_eq!(forked.reasoning_effort().as_deref(), Some("xhigh"));
}

#[test]
fn catalog_reasoning_efforts_parse_from_models_payload() {
    let info: copilot_auth::CopilotModelInfo = serde_json::from_value(json!({
        "id": "gpt-6.1-sol",
        "capabilities": {"supports": {"reasoning_effort": ["low", "Medium", "high"]}}
    }))
    .unwrap();
    assert_eq!(info.reasoning_efforts(), vec!["low", "medium", "high"]);
    let bare: copilot_auth::CopilotModelInfo =
        serde_json::from_value(json!({"id": "gpt-4o", "capabilities": {}})).unwrap();
    assert!(bare.reasoning_efforts().is_empty());
}

#[test]
fn reasoning_effort_validated_against_catalog_and_sent_per_api() {
    let provider = make_test_provider(vec![]);
    provider.model_efforts.write().unwrap().insert(
        "gpt-6.1-sol".to_string(),
        vec!["low".into(), "medium".into(), "high".into()],
    );
    provider.set_model("gpt-6.1-sol").unwrap();
    assert!(provider.set_reasoning_effort("max").is_err());
    provider.set_reasoning_effort("High").unwrap();
    assert_eq!(provider.available_efforts(), vec!["low", "medium", "high"]);

    let mut responses = json!({});
    provider.add_reasoning_effort_parameter(&mut responses, "gpt-6.1-sol", true);
    assert_eq!(responses, json!({"reasoning": {"effort": "high"}}));
    let mut chat = json!({});
    provider.add_reasoning_effort_parameter(&mut chat, "gpt-6.1-sol", false);
    assert_eq!(chat, json!({"reasoning_effort": "high"}));

    // Switching to a model without catalog support never sends the level.
    let mut other = json!({});
    provider.add_reasoning_effort_parameter(&mut other, "gpt-4o", false);
    assert_eq!(other, json!({}));
}

#[test]
fn sonnet5_effort_fallback_without_catalog() {
    let provider = make_test_provider(vec![]);
    provider.set_model("claude-sonnet-5").unwrap();
    provider.set_reasoning_effort("max").unwrap();
    provider.set_model("gpt-6.1-sol").unwrap();
    assert!(provider.set_reasoning_effort("high").is_err());
    assert_eq!(provider.reasoning_effort(), None);
}
