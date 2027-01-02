use super::*;

#[test]
fn routing_review_sort_overlay_rejects_typos_and_validates_config() {
    let _lock = ENV_LOCK.lock();
    let _env = isolate_routing_env();
    let config = jcode_base::config::ProviderConfig {
        openrouter_sort: Some("latency".into()),
        ..Default::default()
    };
    for invalid in ["prcie", "random", "PRICE", "  ", ""] {
        let _sort = EnvVarGuard::set("JCODE_OPENROUTER_SORT", invalid);
        assert!(
            jcode_provider_openrouter::parse_provider_routing_from_env()
                .sort
                .is_none()
        );
        assert_eq!(
            OpenRouterProvider::provider_routing_with_config(&config)
                .sort
                .as_deref(),
            Some("latency"),
            "{invalid}"
        );
    }
    for valid in ["price", "throughput", "latency"] {
        let _sort = EnvVarGuard::set("JCODE_OPENROUTER_SORT", format!(" {valid} "));
        assert_eq!(
            OpenRouterProvider::provider_routing_with_config(&config)
                .sort
                .as_deref(),
            Some(valid)
        );
    }
    let invalid_config = jcode_base::config::ProviderConfig {
        openrouter_sort: Some("prcie".into()),
        ..Default::default()
    };
    assert!(
        OpenRouterProvider::provider_routing_with_config(&invalid_config)
            .sort
            .is_none()
    );
}

fn routing_review_cached_provider(model: &str) -> OpenRouterProvider {
    OpenRouterProvider {
        model: Arc::new(RwLock::new(model.into())),
        endpoints_cache: Arc::new(RwLock::new(HashMap::from([(
            model.into(),
            (
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs(),
                vec![make_endpoint("RankedFast", 100.0, 100.0, true, 0.00001)],
            ),
        )]))),
        ..make_provider()
    }
}

#[test]
fn routing_review_runtime_setter_cannot_serialize_unsupported_sort() {
    let _lock = ENV_LOCK.lock();
    let home = TempDir::new().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    // Legacy endpoint caches resolve HOME directly rather than JCODE_HOME.
    let _legacy_home = EnvVarGuard::set("HOME", home.path());
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for sort in ["prcie", "", "price", " throughput ", "latency"] {
        let (api_base, request_rx) = spawn_single_response_chat_server();
        let provider = OpenRouterProvider {
            api_base,
            supports_model_catalog: false,
            ..routing_review_cached_provider("vendor/routing-sort-review")
        };
        rt.block_on(async {
            provider
                .set_provider_routing(ProviderRouting {
                    sort: Some(sort.into()),
                    ..Default::default()
                })
                .await;
            let mut stream = provider.complete(&[], &[], "", None).await.unwrap();
            while let Some(event) = stream.next().await {
                event.unwrap();
            }
        });
        let request = request_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let body = parse_captured_request_body(&request);
        if let Some(valid) = ProviderRouting::validated_sort(sort) {
            assert_eq!(body["provider"]["sort"], valid);
            assert!(body["provider"].get("order").is_none());
        } else {
            assert!(body["provider"].get("sort").is_none());
            assert_eq!(body["provider"]["order"], serde_json::json!(["RankedFast"]));
        }
    }
}

#[test]
fn routing_review_preferred_provider_matches_sort_order_and_pin_precedence() {
    let _lock = ENV_LOCK.lock();
    let home = TempDir::new().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    // Legacy endpoint caches resolve HOME directly rather than JCODE_HOME.
    let _legacy_home = EnvVarGuard::set("HOME", home.path());
    for model in ["vendor/routing-display-review", "moonshotai/kimi-k2.5"] {
        for sort in ["price", "throughput", "latency"] {
            let provider = routing_review_cached_provider(model);
            assert_eq!(provider.preferred_provider().as_deref(), Some("RankedFast"));
            provider.provider_routing.try_write().unwrap().sort = Some(sort.into());
            assert_eq!(provider.preferred_provider(), None, "{model} {sort}");
            for source in [PinSource::Observed, PinSource::Explicit] {
                *provider.provider_pin.lock().unwrap() = Some(ProviderPin {
                    model: model.into(),
                    provider: "Pinned".into(),
                    source,
                    allow_fallbacks: false,
                    last_cache_read: None,
                });
                assert_eq!(provider.preferred_provider().as_deref(), Some("Pinned"));
                provider.provider_routing.try_write().unwrap().order =
                    Some(vec!["Configured".into()]);
                let expected = if matches!(source, PinSource::Explicit) {
                    "Pinned"
                } else {
                    "Configured"
                };
                assert_eq!(provider.preferred_provider().as_deref(), Some(expected));
                provider.provider_routing.try_write().unwrap().order = None;
            }
            *provider.provider_pin.lock().unwrap() = None;
            provider.provider_routing.try_write().unwrap().order = Some(vec!["Configured".into()]);
            assert_eq!(provider.preferred_provider().as_deref(), Some("Configured"));
            provider.provider_routing.try_write().unwrap().order = Some(vec![]);
            assert_eq!(provider.preferred_provider(), None);
        }
    }
}

#[tokio::test]
async fn empty_configured_order_preserves_sort_and_observed_pin() {
    let _lock = ENV_LOCK.lock();
    let _env = isolate_routing_env();
    let config = jcode_base::config::ProviderConfig {
        openrouter_provider: Some(vec![]),
        openrouter_sort: Some("price".into()),
        ..Default::default()
    };
    let model = "vendor/empty-order";
    let provider = routing_review_cached_provider(model);
    *provider.provider_routing.write().await =
        OpenRouterProvider::provider_routing_with_config(&config);
    let routing = provider.effective_routing(model).await;
    assert_eq!(routing.sort.as_deref(), Some("price"));
    assert!(routing.order.is_none());

    *provider.provider_pin.lock().unwrap() = Some(ProviderPin {
        model: model.into(),
        provider: "Warm".into(),
        source: PinSource::Observed,
        allow_fallbacks: false,
        last_cache_read: None,
    });
    let pinned = provider.effective_routing(model).await;
    assert_eq!(pinned.order, Some(vec!["Warm".to_string()]));
    assert!(pinned.sort.is_none());
    assert!(!pinned.allow_fallbacks);
}
