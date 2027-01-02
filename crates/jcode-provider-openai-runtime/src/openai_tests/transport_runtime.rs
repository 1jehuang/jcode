#[tokio::test]
#[ignore = "requires real OpenAI OAuth credentials"]
async fn live_openai_catalog_lists_gpt_5_4_family() -> Result<()> {
    let Some(catalog) = live_openai_catalog().await? else {
        eprintln!("skipping live OpenAI catalog test: no real OAuth credentials");
        return Ok(());
    };

    jcode_base::provider::populate_context_limits(catalog.context_limits.clone());
    jcode_base::provider::populate_account_models(catalog.available_models.clone());

    assert!(
        catalog
            .available_models
            .iter()
            .any(|model| model.starts_with("gpt-5.4")),
        "expected GPT-5.4 family in live catalog, got {:?}",
        catalog.available_models
    );
    assert!(
        jcode_base::provider::known_openai_model_ids()
            .iter()
            .any(|model| model == "gpt-5.4"),
        "expected GPT-5.4 in display model list"
    );

    let reports_long_context = catalog
        .context_limits
        .get("gpt-5.4")
        .copied()
        .unwrap_or_default()
        >= 1_000_000;
    assert_eq!(
        jcode_base::provider::known_openai_model_ids()
            .iter()
            .any(|model| model == "gpt-5.4[1m]"),
        reports_long_context,
        "displayed 1m alias should follow the live catalog"
    );

    Ok(())
}

#[tokio::test]
#[ignore = "requires real OpenAI OAuth credentials"]
async fn live_openai_gpt_5_4_and_fast_requests_succeed() -> Result<()> {
    let Some(catalog) = live_openai_catalog().await? else {
        eprintln!("skipping live OpenAI response test: no real OAuth credentials");
        return Ok(());
    };
    jcode_base::provider::populate_context_limits(catalog.context_limits.clone());
    jcode_base::provider::populate_account_models(catalog.available_models.clone());

    let Some(plain_response) = live_openai_smoke("gpt-5.4", "JCODE_GPT54_OK").await? else {
        eprintln!("skipping live OpenAI response test: no real OAuth credentials");
        return Ok(());
    };
    assert!(
        plain_response.contains("JCODE_GPT54_OK"),
        "unexpected GPT-5.4 response: {}",
        plain_response
    );

    if catalog
        .available_models
        .iter()
        .any(|model| model == "gpt-5.3-codex-spark")
    {
        let Some(fast_response) =
            live_openai_smoke("gpt-5.3-codex-spark", "JCODE_GPT53_SPARK_OK").await?
        else {
            eprintln!("skipping live OpenAI fast-model test: no real OAuth credentials");
            return Ok(());
        };
        assert!(
            fast_response.contains("JCODE_GPT53_SPARK_OK"),
            "unexpected gpt-5.3-codex-spark response: {}",
            fast_response
        );
    }

    if jcode_base::provider::known_openai_model_ids()
        .iter()
        .any(|model| model == "gpt-5.4[1m]")
    {
        let Some(long_context_response) =
            live_openai_smoke("gpt-5.4[1m]", "JCODE_GPT54_1M_OK").await?
        else {
            eprintln!("skipping live OpenAI 1m test: no real OAuth credentials");
            return Ok(());
        };
        assert!(
            long_context_response.contains("JCODE_GPT54_1M_OK"),
            "unexpected GPT-5.4[1m] response: {}",
            long_context_response
        );
    }

    Ok(())
}

#[test]
fn test_should_prefer_websocket_enabled_for_named_models() {
    assert!(OpenAIProvider::should_prefer_websocket(
        "gpt-5.3-codex-spark"
    ));
    assert!(OpenAIProvider::should_prefer_websocket("gpt-5.3-codex"));
    assert!(OpenAIProvider::should_prefer_websocket("gpt-5"));
    assert!(OpenAIProvider::should_prefer_websocket("codex-mini"));
    assert!(!OpenAIProvider::should_prefer_websocket(""));
}

#[test]
fn test_openai_transport_mode_defaults_to_auto() {
    let mode = OpenAITransportMode::from_config(None);
    assert_eq!(mode.as_str(), "auto");
}

#[test]
fn test_openai_transport_mode_auto_prefers_websocket_for_openai_models() {
    let mode = OpenAITransportMode::from_config(Some("auto"));
    assert_eq!(mode.as_str(), "auto");
    assert!(OpenAIProvider::should_prefer_websocket("gpt-5.4"));
}

#[tokio::test]
async fn test_record_websocket_fallback_sets_cooldown_for_auto_default_models() {
    let cooldowns = Arc::new(RwLock::new(HashMap::new()));
    let streaks = Arc::new(RwLock::new(HashMap::new()));
    let model = "gpt-5.4";

    let (streak, cooldown) = record_websocket_fallback(
        &cooldowns,
        &streaks,
        model,
        WebsocketFallbackReason::StreamTimeout,
    )
    .await;
    assert_eq!(streak, 1);
    assert_eq!(
        cooldown,
        Duration::from_secs(WEBSOCKET_MODEL_COOLDOWN_BASE_SECS)
    );
    assert!(
        websocket_cooldown_remaining(&cooldowns, model)
            .await
            .is_some(),
        "auto websocket default must still be guarded by cooldown after fallback"
    );
}

#[tokio::test]
async fn test_websocket_cooldown_helpers_set_clear_and_expire() {
    let cooldowns = Arc::new(RwLock::new(HashMap::new()));
    let model = "gpt-5.3-codex";

    assert!(
        websocket_cooldown_remaining(&cooldowns, model)
            .await
            .is_none()
    );

    set_websocket_cooldown(&cooldowns, model).await;
    let remaining = websocket_cooldown_remaining(&cooldowns, model).await;
    assert!(remaining.is_some());

    clear_websocket_cooldown(&cooldowns, model).await;
    assert!(
        websocket_cooldown_remaining(&cooldowns, model)
            .await
            .is_none()
    );

    {
        let mut guard = cooldowns.write().await;
        guard.insert(model.to_string(), Instant::now() - Duration::from_secs(1));
    }
    assert!(
        websocket_cooldown_remaining(&cooldowns, model)
            .await
            .is_none()
    );
    assert!(!cooldowns.read().await.contains_key(model));
}

#[test]
fn test_websocket_cooldown_for_streak_scales_and_caps() {
    assert_eq!(
        websocket_cooldown_for_streak(1, WebsocketFallbackReason::StreamTimeout),
        Duration::from_secs(WEBSOCKET_MODEL_COOLDOWN_BASE_SECS)
    );
    assert_eq!(
        websocket_cooldown_for_streak(2, WebsocketFallbackReason::StreamTimeout),
        Duration::from_secs(WEBSOCKET_MODEL_COOLDOWN_BASE_SECS * 2)
    );
    assert_eq!(
        websocket_cooldown_for_streak(3, WebsocketFallbackReason::StreamTimeout),
        Duration::from_secs(WEBSOCKET_MODEL_COOLDOWN_BASE_SECS * 4)
    );
    assert_eq!(
        websocket_cooldown_for_streak(32, WebsocketFallbackReason::StreamTimeout),
        Duration::from_secs(WEBSOCKET_MODEL_COOLDOWN_MAX_SECS)
    );
}

#[test]
fn test_websocket_cooldown_for_reason_adjusts_by_failure_type() {
    assert_eq!(
        websocket_cooldown_for_streak(1, WebsocketFallbackReason::ConnectTimeout),
        Duration::from_secs((WEBSOCKET_MODEL_COOLDOWN_BASE_SECS / 2).max(1))
    );
    assert_eq!(
        websocket_cooldown_for_streak(1, WebsocketFallbackReason::ServerRequestedHttps),
        Duration::from_secs(WEBSOCKET_MODEL_COOLDOWN_BASE_SECS * 5)
    );
    assert_eq!(
        websocket_cooldown_for_streak(32, WebsocketFallbackReason::ServerRequestedHttps),
        Duration::from_secs(WEBSOCKET_MODEL_COOLDOWN_MAX_SECS * 3)
    );
}

#[tokio::test]
async fn test_record_websocket_fallback_tracks_streak_and_cooldown() {
    let cooldowns = Arc::new(RwLock::new(HashMap::new()));
    let streaks = Arc::new(RwLock::new(HashMap::new()));
    let model = "gpt-5.3-codex-spark";

    let (streak1, cooldown1) = record_websocket_fallback(
        &cooldowns,
        &streaks,
        model,
        WebsocketFallbackReason::StreamTimeout,
    )
    .await;
    assert_eq!(streak1, 1);
    assert_eq!(
        cooldown1,
        Duration::from_secs(WEBSOCKET_MODEL_COOLDOWN_BASE_SECS)
    );
    let remaining1 = websocket_cooldown_remaining(&cooldowns, model)
        .await
        .expect("cooldown should be set");
    assert!(remaining1 <= cooldown1);

    let (streak2, cooldown2) = record_websocket_fallback(
        &cooldowns,
        &streaks,
        model,
        WebsocketFallbackReason::StreamTimeout,
    )
    .await;
    assert_eq!(streak2, 2);
    assert_eq!(
        cooldown2,
        Duration::from_secs(WEBSOCKET_MODEL_COOLDOWN_BASE_SECS * 2)
    );
    let remaining2 = websocket_cooldown_remaining(&cooldowns, model)
        .await
        .expect("cooldown should be set");
    assert!(remaining2 <= cooldown2);

    record_websocket_success(&cooldowns, &streaks, model).await;
    assert!(
        websocket_cooldown_remaining(&cooldowns, model)
            .await
            .is_none()
    );
    let normalized = normalize_transport_model(model).expect("normalized model");
    assert!(!streaks.read().await.contains_key(&normalized));
}

#[test]
fn test_websocket_activity_payload_detection() {
    assert!(is_websocket_activity_payload(
        r#"{"type":"response.created","response":{"id":"resp_1"}}"#
    ));
    assert!(is_websocket_activity_payload(
        r#"{"type":"response.reasoning.delta","delta":"thinking"}"#
    ));
    assert!(!is_websocket_activity_payload("not json"));
    assert!(!is_websocket_activity_payload(r#"{"foo":"bar"}"#));
}

#[test]
fn test_websocket_first_activity_payload_counts_typed_control_events() {
    assert!(is_websocket_first_activity_payload(
        r#"{"type":"rate_limits.updated"}"#
    ));
    assert!(is_websocket_first_activity_payload(
        r#"{"type":"session.created","session":{}}"#
    ));
    assert!(!is_websocket_first_activity_payload(r#"{"foo":"bar"}"#));
    assert!(!is_websocket_first_activity_payload("not json"));
}

#[test]
fn test_websocket_completion_timeout_is_long_enough_for_reasoning() {
    let timeout = std::hint::black_box(
        jcode_provider_openai::websocket_health::WEBSOCKET_COMPLETION_TIMEOUT_SECS,
    );
    assert!(
        timeout >= 120,
        "completion timeout regressed to {}s; reasoning models may need several minutes",
        timeout
    );
}

#[test]
fn test_stream_activity_event_treats_any_stream_event_as_activity() {
    assert!(is_stream_activity_event(&StreamEvent::ThinkingStart));
    assert!(is_stream_activity_event(&StreamEvent::ThinkingDelta(
        "working".to_string()
    )));
    assert!(is_stream_activity_event(&StreamEvent::TextDelta(
        "hello".to_string()
    )));
    assert!(is_stream_activity_event(&StreamEvent::MessageEnd {
        stop_reason: None
    }));
}

#[test]
fn test_websocket_activity_payload_counts_response_completed() {
    assert!(is_websocket_activity_payload(
        r#"{"type":"response.completed","response":{"status":"completed"}}"#
    ));
}

#[test]
fn test_websocket_activity_payload_counts_in_progress_events() {
    assert!(is_websocket_activity_payload(
        r#"{"type":"response.in_progress","response":{"status":"in_progress"}}"#
    ));
}

#[test]
fn test_websocket_activity_payload_ignores_non_response_events() {
    assert!(!is_websocket_activity_payload(
        r#"{"type":"session.created","session":{}}"#
    ));
    assert!(!is_websocket_activity_payload(
        r#"{"type":"rate_limits.updated"}"#
    ));
    assert!(!is_websocket_activity_payload(r#"not json at all"#));
}

#[test]
fn test_websocket_remaining_timeout_secs_uses_idle_time_budget() {
    let recent = Instant::now() - Duration::from_secs(2);
    let remaining = websocket_remaining_timeout_secs(recent, 8).expect("still within budget");
    assert!(
        (6..=7).contains(&remaining),
        "expected remaining idle budget near 6-7s, got {remaining}"
    );
}

#[test]
fn test_websocket_remaining_timeout_secs_expires_after_budget() {
    let expired = Instant::now() - Duration::from_secs(9);
    assert!(websocket_remaining_timeout_secs(expired, 8).is_none());
}

#[test]
fn test_websocket_next_activity_timeout_uses_request_start_before_first_event() {
    let ws_started_at = Instant::now() - Duration::from_secs(3);
    let last_api_activity_at = Instant::now() - Duration::from_secs(1);
    let remaining =
        websocket_next_activity_timeout_secs(ws_started_at, last_api_activity_at, false)
            .expect("first-event timeout should still be active");
    assert!(
        (5..=6).contains(&remaining),
        "expected first-event timeout near 5-6s, got {remaining}"
    );
}

#[test]
fn test_websocket_next_activity_timeout_resets_after_api_activity() {
    let ws_started_at = Instant::now() - Duration::from_secs(299);
    let last_api_activity_at = Instant::now() - Duration::from_secs(2);
    let remaining = websocket_next_activity_timeout_secs(ws_started_at, last_api_activity_at, true)
        .expect("idle timeout should use last activity, not total request age");
    assert!(
        remaining
            >= jcode_provider_openai::websocket_health::WEBSOCKET_COMPLETION_TIMEOUT_SECS
                .saturating_sub(3),
        "expected full idle budget to reset after activity, got {remaining}"
    );
}

#[test]
fn test_websocket_activity_timeout_kind_labels_first_and_next() {
    assert_eq!(websocket_activity_timeout_kind(false), "first");
    assert_eq!(websocket_activity_timeout_kind(true), "next");
}

#[test]
fn test_websocket_completion_timeout_extends_with_configured_idle_budget() {
    use crate::websocket_health::websocket_next_activity_timeout_secs_with_completion;
    // A custom completion budget larger than the default should be honored
    // once API activity has been seen (issue #434).
    let ws_started_at = Instant::now() - Duration::from_secs(400);
    let last_api_activity_at = Instant::now() - Duration::from_secs(2);
    let remaining = websocket_next_activity_timeout_secs_with_completion(
        ws_started_at,
        last_api_activity_at,
        true,
        600,
    )
    .expect("custom idle budget should still be active");
    assert!(
        remaining >= 595,
        "expected near-full 600s idle budget, got {remaining}"
    );
    // And an exhausted custom budget still expires.
    let stale_activity = Instant::now() - Duration::from_secs(601);
    assert!(
        websocket_next_activity_timeout_secs_with_completion(
            ws_started_at,
            stale_activity,
            true,
            600,
        )
        .is_none()
    );
}

#[test]
fn test_format_status_duration_uses_compact_human_labels() {
    assert_eq!(format_status_duration(Duration::from_secs(9)), "9s");
    assert_eq!(format_status_duration(Duration::from_secs(125)), "2m 5s");
    assert_eq!(format_status_duration(Duration::from_secs(7260)), "2h 1m");
}

#[test]
fn test_summarize_websocket_fallback_reason_classifies_common_failures() {
    assert_eq!(
        summarize_websocket_fallback_reason("WebSocket connect timed out after 8s"),
        "connect timeout"
    );
    assert_eq!(
        summarize_websocket_fallback_reason(
            "WebSocket stream timed out waiting for first websocket activity (8s)"
        ),
        "first response timeout"
    );
    assert_eq!(
        summarize_websocket_fallback_reason(
            "WebSocket stream timed out waiting for next websocket activity (300s)"
        ),
        "stream timeout"
    );
    assert_eq!(
        summarize_websocket_fallback_reason("server requested fallback"),
        "server requested https"
    );
    assert_eq!(
        summarize_websocket_fallback_reason("WebSocket stream closed before response.completed"),
        "stream closed early"
    );
}

#[test]
fn test_normalize_transport_model_trims_and_lowercases() {
    assert_eq!(
        normalize_transport_model("  GPT-5.4  "),
        Some("gpt-5.4".to_string())
    );
    assert_eq!(normalize_transport_model("   \t\n  "), None);
}

#[tokio::test]
async fn test_record_websocket_success_clears_normalized_keys() {
    let cooldowns = Arc::new(RwLock::new(HashMap::new()));
    let streaks = Arc::new(RwLock::new(HashMap::new()));
    let canonical = "gpt-5.4";

    record_websocket_fallback(
        &cooldowns,
        &streaks,
        canonical,
        WebsocketFallbackReason::StreamTimeout,
    )
    .await;
    assert!(
        websocket_cooldown_remaining(&cooldowns, canonical)
            .await
            .is_some()
    );

    record_websocket_success(&cooldowns, &streaks, " GPT-5.4 ").await;

    assert!(
        websocket_cooldown_remaining(&cooldowns, canonical)
            .await
            .is_none(),
        "success should clear normalized cooldown entries"
    );
    assert!(
        !streaks.read().await.contains_key(canonical),
        "success should clear normalized failure streak entries"
    );
}

#[tokio::test]
async fn persistent_ws_does_not_reuse_response_cancelled_before_completion() {
    let _env_lock = jcode_base::storage::lock_test_env();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test websocket listener");
    let addr = listener.local_addr().expect("listener local addr");
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept websocket client");
        let mut ws = tokio_tungstenite::accept_async(stream)
            .await
            .expect("accept websocket handshake");
        let request = ws
            .next()
            .await
            .expect("receive continuation request")
            .expect("valid continuation request");
        assert!(matches!(request, WsMessage::Text(_)));
        ws.send(WsMessage::Text(
            r#"{"type":"response.created","response":{"id":"resp_cancelled"}}"#.into(),
        ))
        .await
        .expect("send response.created");
        ws.send(WsMessage::Text(
            r#"{"type":"response.output_text.delta","delta":"partial"}"#.into(),
        ))
        .await
        .expect("send partial response event");
    });

    let (client_ws, _) = connect_ws(format!("ws://{}", addr))
        .await
        .expect("connect websocket client");
    let persistent_ws = Arc::new(Mutex::new(Some(PersistentWsState {
        ws_stream: client_ws,
        identity: openai_websocket_prewarm::prewarm_identity(&prewarm_test_credentials(), None, None),
        cache_key: None,
        last_response_id: "resp_previous".to_string(),
        connected_at: Instant::now(),
        last_activity_at: Instant::now(),
        last_response_completed_at: Instant::now(),
        message_count: 1,
        last_input_item_count: 1,
        last_response_output: Vec::new(),
        last_input_item_hashes: persistent_ws_input_item_hashes(&[
            serde_json::json!({"type":"message","role":"user","content":"first"}),
        ]),
    })));
    let (tx, rx) = mpsc::channel(1);
    drop(rx); // Mirrors a soft interrupt cancelling the active stream consumer.

    let result = try_persistent_ws_continuation(
        &persistent_ws,
        &Arc::new(RwLock::new(prewarm_test_credentials())),
        &serde_json::json!({"model": "gpt-5.6-sol"}),
        &[
            serde_json::json!({"type": "message", "role": "user", "content": "first"}),
            serde_json::json!({"type": "message", "role": "user", "content": "interrupt"}),
        ],
        2,
        &tx,
    )
    .await;

    assert!(matches!(result, PersistentWsResult::Success));
    assert!(
        persistent_ws.lock().await.is_none(),
        "an incomplete response may contain unseen tool calls and must not be reused"
    );
    server.await.expect("test websocket server");
}

#[tokio::test]
async fn persistent_ws_rejects_identity_changed_by_another_fork() {
    let _env_lock = jcode_base::storage::lock_test_env();
    let (state, server) = test_persistent_ws_state().await;
    let persistent_ws = Arc::new(Mutex::new(Some(state)));
    let mut credentials = prewarm_test_credentials();
    credentials.access_token = "another-account-token".into();
    let (tx, _rx) = mpsc::channel(10);
    let result = try_persistent_ws_continuation(
        &persistent_ws,
        &Arc::new(RwLock::new(credentials)),
        &serde_json::json!({"model":"gpt-5.6-sol"}),
        &[
            serde_json::json!({"role":"user", "content":"previous"}),
            serde_json::json!({"role":"user", "content":"new account"}),
        ],
        2,
        &tx,
    )
    .await;
    assert!(matches!(result, PersistentWsResult::NotAvailable));
    assert!(persistent_ws.lock().await.is_none());
    tokio::time::timeout(Duration::from_secs(1), server)
        .await
        .expect("stale authenticated socket should close")
        .expect("server task");
}

#[tokio::test]
async fn persistent_ws_rechecks_identity_after_presend_backpressure() {
    let _env_lock = jcode_base::storage::lock_test_env();
    let (state, server) = test_persistent_ws_state().await;
    let persistent_ws = Arc::new(Mutex::new(Some(state)));
    let credentials = Arc::new(RwLock::new(prewarm_test_credentials()));
    let (tx, mut rx) = mpsc::channel(1);
    let socket = Arc::clone(&persistent_ws);
    let shared_credentials = Arc::clone(&credentials);
    let continuation = tokio::spawn(async move {
        try_persistent_ws_continuation(
            &socket,
            &shared_credentials,
            &serde_json::json!({"model":"gpt-5.6-sol"}),
            &[
                serde_json::json!({"role":"user", "content":"previous"}),
                serde_json::json!({"role":"user", "content":"new account"}),
            ],
            2,
            &tx,
        )
        .await
    });
    // The initial identity check has passed. The SendingRequest event is
    // blocked behind ConnectionType in our one-slot channel on this runtime.
    let event = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(event, StreamEvent::ConnectionType { .. }));
    credentials.write().await.access_token = "changed-before-send".into();
    tokio::time::timeout(Duration::from_secs(1), async {
        while rx.recv().await.is_some() {}
    })
    .await
    .expect("changed credentials must stop continuation without generation");
    assert!(matches!(
        continuation.await.unwrap(),
        PersistentWsResult::NotAvailable
    ));
    assert!(persistent_ws.lock().await.is_none());
    tokio::time::timeout(Duration::from_secs(1), server)
        .await
        .expect("stale socket must close before generation")
        .unwrap();
}

#[tokio::test]
async fn fresh_ws_error_event_keeps_the_server_retry_delay() {
    let _env_lock = jcode_base::storage::lock_test_env();
    let home = tempfile::TempDir::new().unwrap();
    let _home = EnvVarGuard::set_path("JCODE_HOME", home.path());
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let _base = EnvVarGuard::set("JCODE_OPENAI_API_BASE", &format!("http://{addr}/v1"));
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        ws.next().await.unwrap().unwrap();
        let error = serde_json::json!({"type":"error", "error":{
            "code":"rate_limit_exceeded", "message":"Slow down.", "retry_after":4
        }});
        ws.send(WsMessage::Text(error.to_string())).await.unwrap();
        while ws.next().await.is_some() {}
    });
    let (tx, _rx) = mpsc::channel(64);
    let start = std::time::Instant::now();
    let failure = tokio::time::timeout(
        Duration::from_secs(10),
        openai_stream_runtime::stream_response_websocket_persistent(
            Arc::new(RwLock::new(prewarm_test_credentials())),
            None,
            &serde_json::json!({"model":"gpt-5.6-sol", "input":[]}),
            tx,
            Arc::new(Mutex::new(None)),
            0,
        ),
    )
    .await
    .expect("an error event ends the attempt")
    .unwrap_err();
    server.abort();
    let error = failure.into_error();
    assert_eq!(
        error.to_string(),
        "Stream error: rate_limit_exceeded: Slow down."
    );
    let delay = jcode_provider_core::retry_after::retry_after_from_error(&error)
        .expect("lost the server's retry delay");
    let requested = Duration::from_secs(4);
    assert!(
        (requested.saturating_sub(start.elapsed())..=requested).contains(&delay),
        "{delay:?}"
    );
}
