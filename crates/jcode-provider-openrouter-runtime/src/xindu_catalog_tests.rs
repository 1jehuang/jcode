use super::*;

#[test]
fn xindu_is_selectable_without_changing_automatic_provider_selection() {
    let _lock = ENV_LOCK.lock();
    let temp = TempDir::new().unwrap();
    let _home = EnvVarGuard::set("HOME", temp.path());
    let _config = EnvVarGuard::set("JCODE_HOME", temp.path().join("profile"));
    let _isolated = isolate_openrouter_autodetect_env();
    let _router = EnvVarGuard::remove("OPENROUTER_API_KEY");
    let _key = EnvVarGuard::set("XINDU_API_KEY", "fixture-only");
    assert!(autodetected_openai_compatible_profile().is_none());
    let _peer = EnvVarGuard::set("NOVITA_API_KEY", "peer-only");
    assert_eq!(
        autodetected_openai_compatible_profile().unwrap().id,
        "novita"
    );
    let selected = OpenRouterProvider::new_openai_compatible_profile_runtime(
        jcode_base::provider_catalog::XINDU_PROFILE,
    )
    .unwrap();
    assert_eq!(selected.profile_id.as_deref(), Some("xindu"));
    assert_eq!(selected.model(), "gpt-6.3-astra");
}

#[test]
fn xindu_refresh_keeps_the_last_live_routes_and_uses_its_own_key() {
    let _lock = ENV_LOCK.lock();
    let temp = TempDir::new().unwrap();
    let _home = EnvVarGuard::set("HOME", temp.path());
    let _config = EnvVarGuard::set("JCODE_HOME", temp.path().join("profile"));
    let _isolated = isolate_openrouter_autodetect_env();
    let _openai = EnvVarGuard::set("OPENAI_API_KEY", "unrelated");
    let _missing = EnvVarGuard::remove("XINDU_API_KEY");
    let profile = jcode_base::provider_catalog::XINDU_PROFILE;
    let build = || OpenRouterProvider::new_openai_compatible_profile_runtime(profile);
    assert!(build().is_err());

    let _key = EnvVarGuard::set("XINDU_API_KEY", "fixture-only");
    let mut provider = build().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    provider.api_base = format!("http://{}/v1", listener.local_addr().unwrap());
    let (tx, requests) = mpsc::channel();
    let server = std::thread::spawn(move || {
        for (status, body) in [
            (
                "200 OK",
                r#"{"object":"list","data":[{"id":"first-live-model","object":"model"}]}"#,
            ),
            (
                "200 OK",
                r#"{"object":"list","data":[{"id":"future-live-model","object":"model"}]}"#,
            ),
            ("401 Unauthorized", r#"{"error":{"message":"denied"}}"#),
            ("200 OK", "not a model list"),
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut request = String::new();
            let mut reader = std::io::BufReader::new(&stream);
            while !request.ends_with("\r\n\r\n") {
                assert_ne!(
                    std::io::BufRead::read_line(&mut reader, &mut request).unwrap(),
                    0
                );
            }
            tx.send(request).unwrap();
            write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    let check_request = || {
        let request = requests.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(request.starts_with("GET /v1/models "));
        assert!(
            request
                .to_ascii_lowercase()
                .contains("authorization: bearer fixture-only")
        );
        assert!(!request.contains("unrelated"));
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    {
        let _missing = EnvVarGuard::remove("XINDU_API_KEY");
        assert!(runtime.block_on(provider.refresh_model_catalog()).is_err());
        assert!(requests.try_recv().is_err());
    }

    runtime.block_on(provider.prefetch_models()).unwrap();
    check_request();
    runtime.block_on(provider.prefetch_models()).unwrap();
    assert!(requests.try_recv().is_err());
    assert!(
        provider
            .available_models_for_switching()
            .iter()
            .any(|id| id == "first-live-model")
    );

    runtime.block_on(provider.refresh_model_catalog()).unwrap();
    check_request();
    let routes = provider.model_routes();
    assert!(routes.iter().any(|route| route.available
        && route.model == "future-live-model"
        && route.provider == "Xindu"
        && route.api_method == "openai-compatible:xindu"));
    assert!(!routes.iter().any(|route| route.model == "first-live-model"));
    for _ in 0..2 {
        assert!(runtime.block_on(provider.refresh_model_catalog()).is_err());
        check_request();
        assert_eq!(provider.model_routes(), routes);
    }
    server.join().unwrap();
    assert!(runtime.block_on(provider.refresh_model_catalog()).is_err());
    assert_eq!(provider.model_routes(), routes);

    let mut restored = build().unwrap();
    assert!(
        !restored
            .available_models_for_switching()
            .iter()
            .any(|id| id == "future-live-model")
    );
    restored.api_base = provider.api_base;
    runtime.block_on(restored.prefetch_models()).unwrap();
    assert_eq!(restored.model_routes(), routes);
}
