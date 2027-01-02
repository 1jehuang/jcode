use super::*;

#[tokio::test]
async fn byok_gateway_api_fallback_preserves_local_clock_history() -> Result<()> {
    use jcode_serverless::auth_proxy::GRANT_HEADER;
    use serde_json::{Value, json};

    if !isolated_gateway_test("byok_gateway_api_fallback_preserves_local_clock_history")? {
        return Ok(());
    }
    let storage = tempfile::tempdir()?;
    let mut manifest: Value = serde_json::from_str(&openai_routing_response())?;
    manifest["routing"]["routes"][0]["known_exhausted"] = true.into();
    manifest["routing"]["routes"][1]["account_key"] = "openai-api".into();
    let (provider, server) = openai_mock(vec![
        ("get /v1/vault/routing ", 200, manifest.to_string()),
        (
            "x-jcode-provider: openai#2\r\n",
            200,
            credential(ALTERNATE_SECRET),
        ),
        (
            "authorization: bearer sk-alternate-regression-secret|model|gpt-6.3-astra|effort|persistent-clock-history",
            200,
            responses_sse("ok"),
        ),
    ])
    .await;
    let signer = TenantGrantSigner::new(SecretString::new("clock-test-key"));
    let grant = signer.issue(&TenantId::remote("clock-test")?, "openai", 60);
    let gateway = start_agent_gateway(
        "127.0.0.1:0".parse()?,
        storage.path().to_owned(),
        provider.proxy_endpoint.clone(),
        signer,
        Arc::new(move |_, _| Ok(provider.fork())),
    )
    .await?;
    let response = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(12))
        .build()?
        .post(format!("http://{}/v1/sessions/clock/turn", gateway.addr()))
        .header(GRANT_HEADER, grant.expose())
        .json(&json!({"provider":"openai", "prompt":"continue", "context": {
            "route": {"model":"gpt-6.3-astra", "api_method":"openai-oauth@a"},
            "allow_account_failover":true, "allow_model_fallback":false, "reasoning_effort":"persistent",
            "history":[
                {"role":"user", "content":[{"type":"text", "text":"What time is it?"}]},
                {"role":"assistant", "content":[{"type":"tool_use", "id":PRIOR_CLOCK_ID, "name":"clock", "input":{"action":"curr_time"}}]},
                {"role":"user", "content":[{"type":"tool_result", "tool_use_id":PRIOR_CLOCK_ID, "content":PRIOR_CLOCK_TIME}]},
                {"role":"assistant", "content":[{"type":"text", "text":"14:20 UTC"}]}
            ]
        }}))
        .send()
        .await;
    server.await?;
    let result: Value = response?.error_for_status()?.json().await?;
    assert_eq!(result["served_account"], "openai-api");
    assert_eq!(result["served_model"], "gpt-6.3-astra");
    assert_eq!(result["response"], "ok");
    // The selected OAuth route failed over to an API key. Only the new
    // response (3 input, 2 output) is covered, not the submitted history.
    assert_eq!(
        result["session_api_cost"],
        json!({"nanos":"104000", "partial":true})
    );
    Ok(())
}

#[tokio::test]
async fn byok_gateway_streams_api_fallback_before_turn_completion() -> Result<()> {
    use futures::{AsyncBufReadExt, TryStreamExt, io::BufReader};
    use jcode_serverless::{
        auth_proxy::GRANT_HEADER,
        gateway::{
            RESPONSE_USAGE_HEADER, SERVING_MODEL_HEADER, STREAM_TURN_HEADER, TURN_ID_HEADER,
        },
    };
    use serde_json::{Value, json};

    if !isolated_gateway_test("byok_gateway_streams_api_fallback_before_turn_completion")? {
        return Ok(());
    }
    let storage = tempfile::tempdir()?;
    let mut manifest: Value = serde_json::from_str(&openai_routing_response())?;
    manifest["routing"]["routes"][0]["known_exhausted"] = true.into();
    manifest["routing"]["routes"][1]["account_key"] = "openai-api".into();
    // Withhold response.completed until the client sees the actual serving
    // identity. A progress event flushed only at turn end cannot pass.
    let (release, gate) = tokio::sync::oneshot::channel();
    let (provider, server) = native_mock(
        "openai",
        vec![
            ("get /v1/vault/routing ", 200, manifest.to_string()),
            (
                "x-jcode-provider: openai#2\r\n",
                200,
                credential(ALTERNATE_SECRET),
            ),
            (
                "authorization: bearer sk-alternate-regression-secret|model|gpt-future-native-2077",
                200,
                format!(
                    "data: {}\n\ndata: {}\n\n",
                    json!({"type":"response.output_text.delta", "delta":"API fallback reply"}),
                    json!({"type":"response.completed", "response":{
                        "id":"response-test", "model":"gpt-actual-2077",
                        "usage":{"input_tokens":3, "output_tokens":2, "input_tokens_details":{"cached_tokens":2,"cache_write_tokens":0}}
                    }}),
                ),
            ),
        ],
        Some(gate),
    )
    .await;
    let signer = TenantGrantSigner::new(SecretString::new("fallback-test-key"));
    let grant = signer.issue(&TenantId::remote("fallback-test")?, "openai", 60);
    let gateway = start_agent_gateway(
        "127.0.0.1:0".parse()?,
        storage.path().to_owned(),
        provider.proxy_endpoint.clone(),
        signer,
        Arc::new(move |_, _| Ok(provider.fork())),
    )
    .await?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(10))
        .build()?;
    let session = format!("http://{}/v1/sessions/fallback", gateway.addr());
    let measured = json!({"input_tokens":3, "output_tokens":2, "cache_read_input_tokens":2,
        "cache_creation_input_tokens":0, "input_includes_cache":true});
    let lookup =
        async |path: &str, opt_in: Option<&str>, counters: bool, status: u16| -> Result<Value> {
            let mut request = client
                .get(format!("{session}/turns/reply/{path}"))
                .header(GRANT_HEADER, grant.expose());
            if let Some(value) = opt_in {
                request = request.header(SERVING_MODEL_HEADER, value);
            }
            if counters {
                request = request.header(RESPONSE_USAGE_HEADER, "1");
            }
            let response = request.send().await?;
            assert_eq!(response.status().as_u16(), status);
            let result: Value = response.json().await?;
            assert_eq!(result["served_account"], "openai-api");
            Ok(result)
        };
    let response = client
        .post(format!("{session}/turn"))
        .header(GRANT_HEADER, grant.expose())
        .header(TURN_ID_HEADER, "reply")
        .header(RESPONSE_USAGE_HEADER, "1")
        .header(STREAM_TURN_HEADER, "1")
        .json(&json!({
            "prompt": "reply", "provider": "openai",
            "context": {
                "route": {"model": "gpt-future-native-2077", "api_method": "openai-oauth@a"},
                "allow_account_failover": true
            }
        }))
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        response.headers()[reqwest::header::CONTENT_TYPE],
        "text/event-stream"
    );
    let body = response
        .bytes_stream()
        .map_err(std::io::Error::other)
        .into_async_read();
    let mut lines = BufReader::new(body).lines();
    let mut release = Some(release);
    let mut ended = false;
    let mut models = Vec::new();
    let mut last_seq = 0;
    while let Some(line) = lines.try_next().await? {
        for secret in [ALTERNATE_SECRET, TEST_GRANT, grant.expose()] {
            assert!(
                !line.contains(secret),
                "credential leaked in gateway stream"
            );
        }
        let Some(data) = line.strip_prefix("data: ") else {
            continue;
        };
        assert!(!ended, "unexpected event after terminal response");
        let frame: Value = serde_json::from_str(data)?;
        if frame["type"] == "end" {
            assert!(release.is_none(), "no live serving account before end");
            assert_eq!(frame["status"], "200 OK");
            let receipt: Value = serde_json::from_str(frame["body"].as_str().unwrap())?;
            assert_eq!(receipt["response"], "API fallback reply");
            assert_eq!(receipt["served_account"], "openai-api");
            assert_eq!(receipt["served_model"], "gpt-actual-2077");
            assert!(receipt.get("session_api_cost").is_none(), "unknown model");
            assert_eq!(receipt["response_usage"], measured);
            assert!(receipt.get("usage").is_none());
            assert!(receipt.get("api_cost_usd").is_none());
            ended = true;
        } else if let Some(account) = frame.get("served_account") {
            assert_eq!(frame["type"], "progress");
            assert_eq!(account, "openai-api");
            let seq = frame["seq"].as_u64().unwrap();
            assert!(seq > last_seq);
            last_seq = seq;
            models.push(frame["served_model"].as_str().unwrap().to_owned());
            if let Some(release) = release.take() {
                assert!(frame.get("response_usage").is_none());
                let poll = lookup("progress", None, true, 200).await?;
                assert!(poll.get("response_usage").is_none());
                assert_eq!(poll["served_model"], "gpt-future-native-2077");
                let old = lookup("result", None, false, 202).await?;
                assert!(old.get("served_model").is_none());
                let new = lookup("result", Some("1"), true, 202).await?;
                assert!(new.get("response_usage").is_none());
                assert_eq!(new["served_model"], poll["served_model"]);
                release.send(()).unwrap();
            }
        }
    }
    assert!(ended, "missing terminal response");
    assert_eq!(models, ["gpt-future-native-2077", "gpt-actual-2077"]);
    for (opt_in, counters) in [
        (None, false),
        (Some("0"), false),
        (Some("1"), false),
        (Some("1"), true),
    ] {
        let result = lookup("result", opt_in, counters, 200).await?;
        let mut expected = json!({
            "session_id":"fallback", "turn_id":"reply", "response":"API fallback reply",
            "served_account":"openai-api"
        });
        if opt_in == Some("1") {
            expected["served_model"] = "gpt-actual-2077".into();
        }
        if counters {
            expected["response_usage"] = measured.clone();
        }
        assert_eq!(result, expected);
    }
    server.await?;
    Ok(())
}
