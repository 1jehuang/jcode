//! Attribute completed Messages responses to the credential used for the request.
use super::*;
use crate::sse_types::UsageInfo;

pub(super) fn update_usage(state: &mut SseStreamState, usage: UsageInfo) {
    state.output_tokens = usage.output_tokens.map(u64::from).or(state.output_tokens);
    state.input_tokens = usage.input_tokens.map(u64::from).or(state.input_tokens);
    state.cache_read_input_tokens = usage
        .cache_read_input_tokens
        .map(u64::from)
        .or(state.cache_read_input_tokens);
    state.cache_creation_input_tokens = usage
        .cache_creation_input_tokens
        .map(u64::from)
        .or(state.cache_creation_input_tokens);
    if let Some(tier) = usage.service_tier {
        jcode_base::logging::info(&format!("Anthropic granted service_tier={tier}"));
        if jcode_env::var("JCODE_LOG_SERVICE_TIER").is_ok() {
            eprintln!("[anthropic] granted service_tier={tier}");
        }
        state.service_tier = Some(tier);
    }
    if let Some(speed) = usage
        .speed
        .filter(|speed| matches!(speed.as_str(), "standard" | "fast"))
    {
        state.speed = Some(speed);
    }
    if let Some(creation) = usage.cache_creation {
        state.cache_creation_5m = creation
            .ephemeral_5m_input_tokens
            .or(state.cache_creation_5m);
        state.cache_creation_1h = creation
            .ephemeral_1h_input_tokens
            .or(state.cache_creation_1h);
    }
}

fn write_ttls(state: &SseStreamState) -> Option<jcode_message_types::CacheWriteTtls> {
    (state.cache_creation_5m.is_some() || state.cache_creation_1h.is_some()).then(|| {
        jcode_message_types::CacheWriteTtls {
            five_minutes: state.cache_creation_5m.unwrap_or(0),
            one_hour: state.cache_creation_1h.unwrap_or(0),
        }
    })
}

fn creation_tokens(state: &SseStreamState) -> Option<u64> {
    state.cache_creation_input_tokens.or_else(|| {
        let ttls = write_ttls(state)?;
        ttls.five_minutes.checked_add(ttls.one_hour)
    })
}

pub(super) async fn send_final_usage(
    tx: &mpsc::Sender<Result<StreamEvent>>,
    state: &SseStreamState,
) {
    if let Some(speed) = &state.speed {
        if tx
            .send(Ok(StreamEvent::ServiceTier {
                tier: speed.clone(),
                requested: None,
            }))
            .await
            .is_err()
        {
            return;
        }
    }
    if [
        state.input_tokens,
        state.output_tokens,
        state.cache_read_input_tokens,
        creation_tokens(state),
    ]
    .iter()
    .any(Option::is_some)
    {
        if state.cache_read_input_tokens.is_some() || state.cache_creation_input_tokens.is_some() {
            jcode_base::logging::info(&format!(
                "Prompt cache: read={:?} created={:?}",
                state.cache_read_input_tokens, state.cache_creation_input_tokens
            ));
        }
        if let Some(ttls) = write_ttls(state)
            && tx
                .send(Ok(StreamEvent::CacheWriteTtls(ttls)))
                .await
                .is_err()
        {
            return;
        }
        if tx
            .send(Ok(StreamEvent::TokenUsage {
                input_tokens: state.input_tokens,
                output_tokens: state.output_tokens,
                cache_read_input_tokens: state.cache_read_input_tokens,
                cache_creation_input_tokens: creation_tokens(state),
            }))
            .await
            .is_err()
        {
            jcode_base::logging::debug(
                "Anthropic terminal usage consumer disconnected after accounting",
            );
        }
    }
}

pub(super) use jcode_base::provider_activity::anthropic_credential_label as credential_label;

pub(super) async fn record(
    is_oauth: bool,
    label: Option<&str>,
    requested_model: &str,
    state: &SseStreamState,
) -> Option<StreamEvent> {
    use jcode_base::provider_activity::{ResponseUsage, UsageDestination};
    let destination = UsageDestination::anthropic(is_oauth, label)?;
    let model = state.served_model.as_deref().unwrap_or(requested_model);
    // Priority queue access is not the same as paid fast inference.
    destination
        .record(
            model,
            state.speed.as_deref(),
            ResponseUsage {
                input: state.input_tokens,
                output: state.output_tokens,
                read: state.cache_read_input_tokens,
                write: creation_tokens(state),
                ttls: write_ttls(state),
            },
        )
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(label: &str, token: &str) -> auth::claude::AnthropicAccount {
        auth::claude::AnthropicAccount {
            record_id: None,
            label: label.into(),
            access: token.into(),
            refresh: String::new(),
            expires: i64::MAX,
            email: None,
            subscription_type: None,
            scopes: vec![],
        }
    }

    #[test]
    fn terminal_http_stream_records_once_in_the_matching_ledger() {
        use std::io::{Read, Write};
        let _lock = jcode_base::storage::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        struct Restore(Vec<(&'static str, Option<std::ffi::OsString>)>);
        impl Drop for Restore {
            fn drop(&mut self) {
                for (key, value) in self.0.drain(..) {
                    match value {
                        Some(value) => jcode_base::env::set_var(key, value),
                        None => jcode_base::env::remove_var(key),
                    }
                }
            }
        }
        let _restore = Restore(
            ["JCODE_HOME", "JCODE_GLOBAL_HOME"]
                .into_iter()
                .map(|key| (key, jcode_env::var_os(key)))
                .collect(),
        );
        jcode_base::env::set_var("JCODE_HOME", home.path());
        jcode_base::env::set_var("JCODE_GLOBAL_HOME", home.path().join("global"));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for (label, terminal, limited, auth_mode) in [
            (Some("captured"), true, false, "none"),
            (None, true, false, "bearer"),
            (None, true, false, "none"),
            (Some("incomplete"), false, false, "none"),
            (Some("quota-limited"), false, true, "none"),
        ] {
            let token = format!("fixture-token-{}", label.unwrap_or("api"));
            if let Some(label) = label {
                let mut saved = auth::claude::JcodeAuthFile::default();
                saved.anthropic_accounts = vec![account(label, &token)];
                saved.active_anthropic_account = Some(label.into());
                auth::claude::save_auth_file(&saved).unwrap();
            }
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let endpoint = format!("http://{}/messages", listener.local_addr().unwrap());
            let server = std::thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .unwrap();
                let mut request = Vec::new();
                loop {
                    let mut chunk = [0; 4096];
                    let read = socket.read(&mut chunk).unwrap();
                    assert!(read > 0);
                    request.extend_from_slice(&chunk[..read]);
                    if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&request[..end]);
                        let length: usize = headers
                            .lines()
                            .find_map(|line| {
                                let (key, value) = line.split_once(':')?;
                                key.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse().unwrap())
                            })
                            .unwrap();
                        if request.len() >= end + 4 + length {
                            let body: serde_json::Value =
                                serde_json::from_slice(&request[end + 4..end + 4 + length])
                                    .unwrap();
                            assert_eq!(body["model"], "unpriced-requested-alias");
                            assert_eq!(body["max_tokens"], 1024);
                            assert_eq!(body["messages"], serde_json::json!([]));
                            assert_eq!(body["stream"], true);
                            break;
                        }
                    }
                }
                let mut body = concat!(
                    "event: message_start\ndata: {\"message\":{\"model\":\"claude-sonnet-4-6\",\"usage\":{\"input_tokens\":100,\"cache_read_input_tokens\":40,\"cache_creation_input_tokens\":30,\"cache_creation\":{\"ephemeral_5m_input_tokens\":10,\"ephemeral_1h_input_tokens\":20}}}}\n\n",
                    "event: message_delta\ndata: {\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":20}}\n\n"
                ).to_string();
                if terminal {
                    // Duplicate terminal frames must not duplicate accounting.
                    body.push_str(
                        "event: message_stop\ndata: {}\n\nevent: message_stop\ndata: {}\n\n",
                    );
                }
                let reset = chrono::Utc::now().timestamp() + 7200;
                let status = if limited {
                    "429 Too Many Requests"
                } else {
                    "200 OK"
                };
                let five = if limited { "1.0" } else { "0.37" };
                write!(socket, "HTTP/1.1 {status}\r\nContent-Type: text/event-stream\r\nanthropic-ratelimit-unified-5h-utilization: {five}\r\nanthropic-ratelimit-unified-7d-utilization: 0.62\r\nanthropic-ratelimit-unified-5h-reset: {reset}\r\nanthropic-ratelimit-unified-7d-reset: {reset}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            });
            runtime.block_on(async {
                let (tx, mut rx) = mpsc::channel(100);
                let mut transport = DirectTransportConfig::from_env();
                transport.api_url = endpoint.clone();
                transport.auth_mode = auth_mode.into();
                transport.oauth_api_url = Some(endpoint);
                let request = ApiRequest {
                    model: "unpriced-requested-alias".into(),
                    max_tokens: 1024,
                    system: None,
                    messages: vec![],
                    tools: None,
                    metadata: None,
                    thinking: None,
                    output_config: None,
                    temperature: None,
                    service_tier: None,
                    stream: true,
                };
                let original_request = serde_json::to_value(&request).unwrap();
                let result = stream_response(
                    Client::builder().no_proxy().build().unwrap(),
                    token,
                    label.is_some(),
                    &request,
                    tx,
                    "unpriced-requested-alias",
                    "test-session",
                    &transport,
                    jcode_provider_core::request_compression::CompressionMode::Off,
                    &mut false,
                    label,
                )
                .await;
                // An attempt borrows the payload, leaving the owner's request
                // intact for retry reshaping after either success or failure.
                assert_eq!(serde_json::to_value(&request).unwrap(), original_request);
                if limited {
                    assert!(result.unwrap_err().to_string().contains("429"));
                } else {
                    result.unwrap();
                }
                let mut prices = Vec::new();
                let mut usage_events = 0;
                let mut ttls = None;
                while let Some(event) = rx.recv().await {
                    match event.unwrap() {
                        StreamEvent::MeteredCost(nanos) => prices.push(nanos),
                        StreamEvent::CacheWriteTtls(value) => ttls = Some(value),
                        StreamEvent::TokenUsage { .. } => {
                            assert_eq!(ttls.map(|t| (t.five_minutes, t.one_hour)), Some((10, 20)));
                            usage_events += 1;
                        }
                        _ => {}
                    }
                }
                assert_eq!(usage_events, if limited { 0 } else { 1 });
                if auth_mode == "bearer" {
                    assert_eq!(prices, vec![Some(769_500)]);
                } else {
                    assert!(prices.is_empty());
                }
                if let Some(label) = label {
                    // Exercise the real response-header hook, not just the
                    // parser. Blocking persistence must not stall SSE delivery.
                    let limits = tokio::time::timeout(std::time::Duration::from_secs(2), async {
                        loop {
                            if let Some(limits) = jcode_base::usage::cached_account_usage_snapshot(
                                jcode_base::usage::MultiAccountProviderKind::Anthropic,
                                label,
                            ) {
                                break limits;
                            }
                            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                        }
                    })
                    .await
                    .unwrap();
                    assert_eq!(
                        limits.five_hour_ratio,
                        Some(if limited { 1.0 } else { 0.37 })
                    );
                    assert_eq!(limits.seven_day_ratio, Some(0.62));
                    assert!(limits.error.is_none());
                    assert_eq!(limits.exhausted, limited);
                }
            });
            server.join().unwrap();
        }
        let rows = jcode_base::provider_activity::anthropic_oauth_usage_summary("captured");
        let today = &rows.iter().find(|(key, _)| key == "Today").unwrap().1;
        assert!(
            today.contains("170 in · 20 out · 40 cached · 30 cache creation"),
            "{today}"
        );
        assert!(
            !today.contains("unknown"),
            "served model should determine price: {today}"
        );
        assert!(
            jcode_base::provider_activity::anthropic_oauth_usage_summary("incomplete")[0]
                .1
                .contains("No recorded usage")
        );
        let spend = jcode_base::provider_activity::spend_snapshot("claude:api-key").unwrap();
        // 100 fresh, 40 reads, 10 short and 20 long writes, 20 output.
        assert!((spend.all_time_usd - 0.0007695).abs() < 1e-12, "{spend:?}");
        assert!(!home.path().join("openai_oauth_usage.json").exists());
        let limits: serde_json::Value = serde_json::from_slice(
            &std::fs::read(home.path().join("anthropic_usage_cache.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            limits.as_object().unwrap().len(),
            3,
            "API-key responses must not record subscription quotas"
        );
    }

    #[test]
    fn reported_speed_not_queue_priority_determines_price() {
        let mut state = SseStreamState::default();
        for speed in ["standard", "fast"] {
            let usage = serde_json::from_value(serde_json::json!({"service_tier":"priority","speed":speed,"cache_creation":{"ephemeral_1h_input_tokens":400}})).unwrap();
            update_usage(&mut state, usage);
            assert_eq!(state.speed.as_deref(), Some(speed));
            assert_eq!(creation_tokens(&state), Some(400));
        }
    }

    #[test]
    fn cumulative_usage_deltas_preserve_missing_fields() {
        let mut state = SseStreamState::default();
        for data in [
            r#"{"delta":{},"usage":{"input_tokens":100,"output_tokens":2,"cache_read_input_tokens":40,"cache_creation_input_tokens":30,"cache_creation":{"ephemeral_5m_input_tokens":10,"ephemeral_1h_input_tokens":20},"service_tier":"standard"}}"#,
            r#"{"delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":120,"output_tokens":20}}"#,
        ] {
            process_sse_event(
                &SseEvent {
                    event_type: "message_delta".into(),
                    data: data.into(),
                },
                &mut state,
                true,
            );
        }
        assert_eq!(state.input_tokens, Some(120));
        assert_eq!(state.output_tokens, Some(20));
        assert_eq!(state.cache_read_input_tokens, Some(40));
        assert_eq!(state.cache_creation_input_tokens, Some(30));
        assert_eq!(state.cache_creation_5m, Some(10));
        assert_eq!(state.cache_creation_1h, Some(20));
        assert_eq!(state.service_tier.as_deref(), Some("standard"));
    }
}
