use super::*;

#[tokio::test]
async fn catalog_request_headers_follow_provider_auth_rules() {
    for base in [
        "https://api.anthropic.com/v1",
        "https://API.ANTHROPIC.COM/v1",
    ] {
        for auth in [
            ProviderAuth::AuthorizationBearer {
                token: "test-key".into(),
                label: "test".into(),
            },
            ProviderAuth::HeaderValue {
                header_name: HeaderName::from_static("x-api-key"),
                value: "test-key".into(),
                label: "test".into(),
            },
        ] {
            let request = auth
                .apply_catalog(Client::new().get(format!("{base}/models")), base)
                .await
                .unwrap()
                .build()
                .unwrap();
            assert_eq!(request.method(), reqwest::Method::GET);
            assert_eq!(request.url().path(), "/v1/models");
            assert_eq!(request.headers()["anthropic-version"], "2023-06-01");
            assert_eq!(request.headers()["x-api-key"], "test-key");
            assert!(request.headers().get("authorization").is_none());
            assert_eq!(request.headers().get_all("x-api-key").iter().count(), 1);
        }
    }

    for base in [
        "https://openrouter.ai/api/v1",
        "https://api.openai.com/v1",
        "http://localhost:11434/v1",
    ] {
        for (auth, expected_header, expected_value) in [
            (
                ProviderAuth::AuthorizationBearer {
                    token: "test-key".into(),
                    label: "test".into(),
                },
                Some("authorization"),
                "Bearer test-key",
            ),
            (
                ProviderAuth::HeaderValue {
                    header_name: HeaderName::from_static("api-key"),
                    value: "test-key".into(),
                    label: "test".into(),
                },
                Some("api-key"),
                "test-key",
            ),
            (
                ProviderAuth::None {
                    label: "test".into(),
                },
                None,
                "",
            ),
        ] {
            let request = auth
                .apply_catalog(Client::new().get(format!("{base}/models")), base)
                .await
                .unwrap()
                .build()
                .unwrap();
            assert!(request.headers().get("anthropic-version").is_none());
            assert!(request.headers().get("x-api-key").is_none());
            if let Some(header) = expected_header {
                assert_eq!(request.headers()[header], expected_value);
            } else {
                assert!(request.headers().is_empty());
            }
        }
    }
}

#[tokio::test]
async fn named_provider_constructor_wires_profile_headers_to_requests_and_catalog() {
    let _lock = ENV_LOCK.lock();
    let _namespace = EnvVarGuard::remove("JCODE_OPENROUTER_CACHE_NAMESPACE");
    let profile: jcode_base::config::NamedProviderConfig = toml::from_str(
        r#"
        base_url = "https://gateway.example/v1"
        api_key = "test-key"
        [headers]
        user-agent = "custom-client/1.0"
        x-custom-gateway = "enabled"
        "#,
    )
    .expect("valid named provider profile");

    let provider = OpenRouterProvider::new_named_openai_compatible("custom-gw", &profile)
        .expect("named provider should construct");
    let auth = (provider.auth)().expect("named provider auth should resolve");

    let req = auth
        .apply(Client::new().post("https://gateway.example/v1/responses"))
        .await
        .unwrap()
        .build()
        .unwrap();
    assert_eq!(req.headers()["authorization"], "Bearer test-key");
    assert_eq!(req.headers()["user-agent"], "custom-client/1.0");
    assert_eq!(req.headers()["x-custom-gateway"], "enabled");

    let cat_req = auth
        .apply_catalog(
            Client::new().get("https://gateway.example/v1/models"),
            "https://gateway.example/v1",
        )
        .await
        .unwrap()
        .build()
        .unwrap();
    assert_eq!(cat_req.headers()["authorization"], "Bearer test-key");
    assert_eq!(cat_req.headers()["user-agent"], "custom-client/1.0");
    assert_eq!(cat_req.headers()["x-custom-gateway"], "enabled");
}
