use super::*;

pub(super) fn spawn_chat_server_with_body(body: &'static str) -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake provider server");
    let addr = listener.local_addr().expect("fake provider addr");
    let (request_tx, request_rx) = mpsc::channel();

    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept fake provider request");
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("set read timeout");
        let mut request = vec![0u8; 16384];
        let n = stream.read(&mut request).unwrap_or(0);
        let request = String::from_utf8_lossy(&request[..n]).into_owned();
        let _ = request_tx.send(request);

        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream
            .write_all(response.as_bytes())
            .expect("write fake provider response");
    });

    (format!("http://{addr}/v1"), request_rx)
}

#[test]
fn compatible_usage_captures_the_profile_not_the_global_slot() {
    use jcode_base::provider_activity::UsageDestination;
    let mut provider = make_custom_compatible_provider();
    let auth = (provider.auth)().unwrap();
    let key = |p: &OpenRouterProvider, auth: &ProviderAuth| match p.usage_destination(auth) {
        Some(UsageDestination::ApiKey(key)) => Some(key),
        None => None,
        _ => panic!("unexpected OAuth spend"),
    };
    assert_eq!(
        key(&provider, &auth).as_deref(),
        Some("openai-compatible:openai-compatible")
    );
    provider.supports_provider_features = true;
    assert_eq!(key(&provider, &auth).as_deref(), Some("openrouter"));
    for profile in ["custom", "deepseek", "claude-via-proxy"] {
        provider.profile_id = Some(profile.into());
        assert_eq!(
            key(&provider, &auth),
            Some(format!("openai-compatible:{profile}"))
        );
    }
    for profile in [
        "kimi",
        "muse-subscription",
        "grok-build",
        "opencode-go",
        "alibaba-coding-plan",
    ] {
        provider.profile_id = Some(profile.into());
        assert_eq!(key(&provider, &auth), None);
    }
    provider.profile_id = Some("zai".into());
    provider.api_base = "https://api.z.ai/api/coding/paas/v4".into();
    assert_eq!(key(&provider, &auth), None);
    provider.api_base = "https://api.z.ai/api/paas/v4".into();
    assert_eq!(
        key(&provider, &auth).as_deref(),
        Some("openai-compatible:zai")
    );
    assert_eq!(
        key(
            &provider,
            &ProviderAuth::None {
                label: "no auth".into()
            }
        ),
        None
    );
    provider.api_base = jcode_base::subscription_catalog::DEFAULT_JCODE_API_BASE.into();
    assert_eq!(
        key(
            &provider,
            &ProviderAuth::AuthorizationBearer {
                label: jcode_base::subscription_catalog::JCODE_API_KEY_ENV.into(),
                token: "test".into()
            }
        ),
        None
    );
    provider.api_base = "https://account.openai.azure.com/openai/v1".into();
    provider.builtin_azure = true;
    provider.profile_id = Some("azure-openai".into());
    assert_eq!(key(&provider, &auth).as_deref(), Some("azure-openai"));
    assert_eq!(
        key(
            &provider,
            &ProviderAuth::AzureEntra {
                label: "entra".into()
            }
        )
        .as_deref(),
        Some("azure-openai")
    );
    provider.api_base = "http://localhost:11434/v1".into();
    assert_eq!(key(&provider, &auth), None);
}

#[test]
fn compatible_usage_is_durable_before_message_end_without_a_tui() {
    use jcode_base::provider_activity::spend_snapshot;
    let _lock = ENV_LOCK.lock();
    let home = TempDir::new().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let _slot = EnvVarGuard::set("JCODE_RUNTIME_PROVIDER", "openrouter");
    std::fs::create_dir_all(home.path().join("cache")).unwrap();
    std::fs::write(
        home.path().join("cache/models_dev_pricing.json"),
        r#"{
      "cached_at_unix_secs": 2000000000,
      "providers":{"deepseek":{"actual":{"input_usd_per_mtok":4.0,"output_usd_per_mtok":20.0,
        "cache_read_usd_per_mtok":0.25,"cache_write_usd_per_mtok":7.0}}}}
    "#,
    )
    .unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        for (body, unknown) in [
            (concat!(
                "data: {\"usage\":{\"prompt_tokens\":100000,\"completion_tokens\":1}}\n\n",
                "data: {\"model\":\"actual\",\"usage\":{\"completion_tokens\":10000,\"prompt_tokens_details\":{\"cached_tokens\":30000,\"cache_write_tokens\":7000}}}\n\n",
                "data: {\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2,\"cached_tokens\":0}}\n\n",
                "data: [DONE]\n\n",
            ), 0),
            ("data: {\"model\":\"actual\",\"usage\":{\"prompt_tokens\":10}}\n\ndata: [DONE]\n\n", 1),
            ("data: [DONE]\n\n", 2),
        ] {
            let (local, _requests) = spawn_chat_server_with_body(body);
            let addr: std::net::SocketAddr = local[7..].split('/').next().unwrap().parse().unwrap();
            let provider = OpenRouterProvider {
                client: Client::builder().no_proxy().resolve("compat.example.test", addr).build().unwrap(),
                api_base: format!("http://compat.example.test:{}/v1",addr.port()),
                profile_id: Some("deepseek".into()),
                supports_model_catalog: false,
                ..make_custom_compatible_provider()
            };
            provider.set_model("alias").unwrap();
            let mut stream = provider.complete(&[], &[], "", None).await.unwrap();
            let mut prices = vec![];
            loop {
                match stream.next().await.unwrap().unwrap() {
                    StreamEvent::MessageEnd { .. } => break,
                    StreamEvent::MeteredCost(nanos) => prices.push(nanos),
                    _ => {}
                }
            }
            assert_eq!(prices, vec![(unknown == 0).then_some(508_500_000)]);
            let spend = spend_snapshot("openai-compatible:deepseek").unwrap();
            assert!((spend.all_time_usd - 0.5085).abs() < 1e-12, "{spend:?}");
            assert_eq!(spend.all_time_unpriced_requests, unknown);
            assert!(spend_snapshot("openrouter").is_none());
        }
    });
}
