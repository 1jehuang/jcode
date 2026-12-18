use super::tests::make_custom_compatible_provider;
use super::tests::spawn_single_response_models_server;
use super::tests::{ENV_LOCK, EnvVarGuard};
use super::*;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Duration;

/// Spawns a single-request HTTP server that captures the raw request bytes and
/// replies with a canned SSE stream. Used by the header-override tests below:
/// the DNS override points the hostname at a local listener, so the full
/// stream path (including retries) is exercised.
fn spawn_header_capturing_server() -> (std::net::SocketAddr, std::sync::mpsc::Receiver<String>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("read timeout");
        let mut buf = vec![0u8; 65536];
        let n = stream.read(&mut buf).unwrap_or(0);
        let _ = tx.send(String::from_utf8_lossy(&buf[..n]).to_string());
        let body = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(response.as_bytes());
    });
    (addr, rx)
}

#[test]
fn config_header_overrides_apply_on_the_wire_and_replace_built_in_user_agent() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    rt.block_on(async {
        let (addr, rx) = spawn_header_capturing_server();
        let host = "override.example.test";
        let client = reqwest::Client::builder()
            .resolve(host, addr)
            .build()
            .expect("client");
        let api_base = format!("http://{host}:{}/zen/go/v1", addr.port());
        let mut overrides = HeaderMap::new();
        overrides.insert(
            reqwest::header::USER_AGENT,
            reqwest::header::HeaderValue::from_static("corp-agent/9.9"),
        );
        overrides.insert(
            reqwest::header::HeaderName::from_static("x-tenant-id"),
            reqwest::header::HeaderValue::from_static("tenant-42"),
        );
        let (tx, mut events) = tokio::sync::mpsc::channel::<anyhow::Result<StreamEvent>>(64);
        super::openrouter_sse_stream::run_stream_with_retries(
            client,
            api_base,
            ProviderAuth::None {
                label: "test".to_string(),
            },
            false,
            overrides,
            std::sync::Arc::new(std::collections::BTreeMap::new()),
            std::sync::Arc::new(std::sync::Mutex::new(
                jcode_base::provider_catalog::RandomHeaderRotation::default(),
            )),
            "conv-headers-1".to_string(),
            serde_json::json!({"model": "m", "messages": [], "stream": true}),
            false,
            tx,
            Arc::new(Mutex::new(None)),
            "m".to_string(),
            false,
            String::new(),
        )
        .await;
        while events.recv().await.is_some() {}
        let raw = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("server captured request");

        let lines: Vec<&str> = raw.lines().take_while(|line| !line.is_empty()).collect();
        let user_agents: Vec<&str> = lines
            .iter()
            .filter(|line| line.to_ascii_lowercase().starts_with("user-agent:"))
            .map(|line| {
                line.split_once(':')
                    .map(|(_, value)| value.trim())
                    .unwrap_or("")
            })
            .collect();
        assert_eq!(
            user_agents,
            vec!["corp-agent/9.9"],
            "exactly one User-Agent, the configured one:\n{raw}"
        );
        assert!(
            lines.contains(&"x-tenant-id: tenant-42"),
            "custom header missing:\n{raw}"
        );
    });
}

#[test]
fn empty_config_header_overrides_keep_default_headers() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    rt.block_on(async {
        let (addr, rx) = spawn_header_capturing_server();
        let host = "plain.example.test";
        let client = reqwest::Client::builder()
            .resolve(host, addr)
            .build()
            .expect("client");
        let api_base = format!("http://{host}:{}/zen/go/v1", addr.port());
        let (tx, mut events) = tokio::sync::mpsc::channel::<anyhow::Result<StreamEvent>>(64);
        super::openrouter_sse_stream::run_stream_with_retries(
            client,
            api_base,
            ProviderAuth::None {
                label: "test".to_string(),
            },
            false,
            HeaderMap::new(),
            std::sync::Arc::new(std::collections::BTreeMap::new()),
            std::sync::Arc::new(std::sync::Mutex::new(
                jcode_base::provider_catalog::RandomHeaderRotation::default(),
            )),
            "conv-headers-2".to_string(),
            serde_json::json!({"model": "m", "messages": [], "stream": true}),
            false,
            tx,
            Arc::new(Mutex::new(None)),
            "m".to_string(),
            false,
            String::new(),
        )
        .await;
        while events.recv().await.is_some() {}
        let raw = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("server captured request");
        let user_agents: Vec<&str> = raw
            .lines()
            .take_while(|line| !line.is_empty())
            .filter(|line| line.to_ascii_lowercase().starts_with("user-agent:"))
            .map(|line| {
                line.split_once(':')
                    .map(|(_, value)| value.trim())
                    .unwrap_or("")
            })
            .collect();
        // Empty overrides must not inject anything: the bare test client has
        // no default UA, so zero is fine; there must never be duplicates.
        assert!(user_agents.len() <= 1, "duplicate User-Agent:\n{raw}");
        assert!(
            !raw.contains("tenant-42"),
            "empty overrides must not leak headers:\n{raw}"
        );
    });
}

#[test]
fn config_header_overrides_apply_to_model_catalog_requests() {
    let _lock = ENV_LOCK.lock();
    let home = tempfile::tempdir().expect("scratch JCODE_HOME");
    let _jcode_home = EnvVarGuard::set("JCODE_HOME", home.path());
    let _guard = EnvVarGuard::remove("JCODE_OPENROUTER_CACHE_NAMESPACE");
    let (api_base, request_rx) = spawn_single_response_models_server(
        r#"{
            "object": "list",
            "data": [
                {"id": "catalog-model", "object": "model", "context_length": 8192}
            ]
        }"#,
    );
    let mut overrides = HeaderMap::new();
    overrides.insert(
        reqwest::header::USER_AGENT,
        reqwest::header::HeaderValue::from_static("corp-agent/9.9"),
    );
    overrides.insert(
        reqwest::header::HeaderName::from_static("x-tenant-id"),
        reqwest::header::HeaderValue::from_static("tenant-42"),
    );
    let provider = OpenRouterProvider {
        api_base,
        model: Arc::new(RwLock::new("catalog-model".to_string())),
        auth: Arc::new(|| {
            Ok(ProviderAuth::AuthorizationBearer {
                token: "sk-catalog".to_string(),
                label: "OPENAI_COMPAT_API_KEY".to_string(),
            })
        }),
        supports_provider_features: false,
        supports_model_catalog: true,
        profile_id: None,
        http_header_overrides: overrides,
        ..make_custom_compatible_provider()
    };

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let fetched = rt
        .block_on(provider.refresh_models())
        .expect("refresh fake model catalog");
    assert_eq!(fetched[0].id, "catalog-model");

    let request = request_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("capture fake provider request");
    let lines: Vec<&str> = request
        .lines()
        .take_while(|line| !line.is_empty())
        .collect();
    let user_agents: Vec<&str> = lines
        .iter()
        .filter(|line| line.to_ascii_lowercase().starts_with("user-agent:"))
        .map(|line| {
            line.split_once(':')
                .map(|(_, value)| value.trim())
                .unwrap_or("")
        })
        .collect();
    assert_eq!(
        user_agents,
        vec!["corp-agent/9.9"],
        "catalog request must carry exactly the configured User-Agent:\n{request}"
    );
    assert!(
        lines.contains(&"x-tenant-id: tenant-42"),
        "catalog request must carry the custom header:\n{request}"
    );
}

#[test]
fn named_openai_compatible_provider_merges_global_and_profile_header_overrides() {
    let _lock = ENV_LOCK.lock();
    let _namespace = EnvVarGuard::remove("JCODE_OPENROUTER_CACHE_NAMESPACE");
    let _key = EnvVarGuard::set("TEST_NAMED_COMPAT_KEY", "test-key");
    let home = tempfile::tempdir().expect("scratch JCODE_HOME");
    let _jcode_home = EnvVarGuard::set("JCODE_HOME", home.path());
    jcode_base::config::Config::invalidate_cache();
    std::fs::write(
        home.path().join("config.toml"),
        r#"
        [provider]
        user_agent = "global-agent/1.0"

        [provider.headers]
        x-tenant-id = "global-tenant"
        x-route = "global-route"
        "#,
    )
    .expect("write scratch config");

    let mut profile = jcode_base::config::NamedProviderConfig {
        base_url: "https://llm.example.com/v1".to_string(),
        api_key_env: Some("TEST_NAMED_COMPAT_KEY".to_string()),
        user_agent: Some("profile-agent/2.0".to_string()),
        ..jcode_base::config::NamedProviderConfig::default()
    };
    profile
        .headers
        .insert("x-route".to_string(), "profile-route".to_string());

    let provider = OpenRouterProvider::new_named_openai_compatible("override-compat", &profile)
        .expect("named profile should initialize");
    let overrides = &provider.http_header_overrides;
    assert_eq!(
        overrides.get("User-Agent").unwrap(),
        "profile-agent/2.0",
        "profile user_agent must beat global"
    );
    assert_eq!(
        overrides.get("x-route").unwrap(),
        "profile-route",
        "profile header must beat the same-named global header"
    );
    assert_eq!(
        overrides.get("x-tenant-id").unwrap(),
        "global-tenant",
        "global-only header must survive"
    );

    jcode_base::config::Config::invalidate_cache();
}

#[test]
fn config_header_overrides_apply_to_endpoint_requests() {
    let _lock = ENV_LOCK.lock();
    let home = tempfile::tempdir().expect("scratch JCODE_HOME");
    let _jcode_home = EnvVarGuard::set("JCODE_HOME", home.path());
    let _guard = EnvVarGuard::remove("JCODE_OPENROUTER_CACHE_NAMESPACE");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind endpoints server");
    let addr = listener.local_addr().expect("endpoints server addr");
    let (request_tx, request_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept endpoints request");
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("set read timeout");
        let mut request = vec![0u8; 8192];
        let n = stream.read(&mut request).unwrap_or(0);
        let _ = request_tx.send(String::from_utf8_lossy(&request[..n]).into_owned());
        let body = r#"{"data":{"endpoints":[]}}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(response.as_bytes());
    });
    let api_base = format!("http://127.0.0.1:{}/v1", addr.port());
    let mut overrides = HeaderMap::new();
    overrides.insert(
        reqwest::header::USER_AGENT,
        reqwest::header::HeaderValue::from_static("corp-agent/9.9"),
    );
    overrides.insert(
        reqwest::header::HeaderName::from_static("x-tenant-id"),
        reqwest::header::HeaderValue::from_static("tenant-42"),
    );
    let provider = OpenRouterProvider {
        api_base,
        supports_provider_features: true,
        supports_model_catalog: true,
        http_header_overrides: overrides,
        ..make_custom_compatible_provider()
    };

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    // The endpoints disk cache keys off the real ~/.jcode regardless of
    // JCODE_HOME, so a shared model id like "some/model" can resolve to a
    // file another run wrote and skip the HTTP request entirely. The
    // listener port makes this run's id unique.
    let model = format!("test-model-{}/headers-override", addr.port());
    let endpoints = rt
        .block_on(provider.fetch_endpoints(&model))
        .expect("fetch fake endpoints");
    assert!(endpoints.is_empty());

    let request = request_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("capture endpoints request");
    let lines: Vec<&str> = request
        .lines()
        .take_while(|line| !line.is_empty())
        .collect();
    let user_agents: Vec<&str> = lines
        .iter()
        .filter(|line| line.to_ascii_lowercase().starts_with("user-agent:"))
        .map(|line| {
            line.split_once(':')
                .map(|(_, value)| value.trim())
                .unwrap_or("")
        })
        .collect();
    assert_eq!(
        user_agents,
        vec!["corp-agent/9.9"],
        "endpoints request must carry exactly the configured User-Agent:\n{request}"
    );
    assert!(
        lines.contains(&"x-tenant-id: tenant-42"),
        "endpoints request must carry the custom header:\n{request}"
    );
}

#[test]
fn invalid_global_header_overrides_fail_provider_construction_with_labeled_error() {
    let _lock = ENV_LOCK.lock();
    let home = tempfile::tempdir().expect("scratch JCODE_HOME");
    let _jcode_home = EnvVarGuard::set("JCODE_HOME", home.path());
    let _namespace = EnvVarGuard::remove("JCODE_OPENROUTER_CACHE_NAMESPACE");
    jcode_base::config::Config::invalidate_cache();
    std::fs::write(
        home.path().join("config.toml"),
        r#"
        [provider.headers]
        "bad header" = "x"
        "#,
    )
    .expect("write scratch config");

    let message = OpenRouterProvider::new_named_openai_compatible(
        "invalid-overrides",
        &jcode_base::config::NamedProviderConfig {
            base_url: "https://llm.example.com/v1".to_string(),
            auth: jcode_base::config::NamedProviderAuth::None,
            ..Default::default()
        },
    )
    .err()
    .map(|error| format!("{error:#}"))
    .expect("invalid global header must fail construction");
    assert!(
        message.contains("has invalid header overrides"),
        "error must explain the invalid header:\n{message}"
    );

    jcode_base::config::Config::invalidate_cache();
}

#[test]
fn invalid_profile_header_overrides_fail_provider_construction_with_labeled_error() {
    let _lock = ENV_LOCK.lock();
    let home = tempfile::tempdir().expect("scratch JCODE_HOME");
    let _jcode_home = EnvVarGuard::set("JCODE_HOME", home.path());
    let _namespace = EnvVarGuard::remove("JCODE_OPENROUTER_CACHE_NAMESPACE");
    jcode_base::config::Config::invalidate_cache();

    let mut profile = jcode_base::config::NamedProviderConfig {
        base_url: "https://llm.example.com/v1".to_string(),
        auth: jcode_base::config::NamedProviderAuth::None,
        ..jcode_base::config::NamedProviderConfig::default()
    };
    profile
        .headers
        .insert("bad header".to_string(), "x".to_string());

    let message = OpenRouterProvider::new_named_openai_compatible("broken-profile", &profile)
        .err()
        .map(|error| format!("{error:#}"))
        .expect("invalid profile header must fail construction");
    assert!(
        message.contains("broken-profile has invalid header overrides"),
        "error must name the profile:\n{message}"
    );

    jcode_base::config::Config::invalidate_cache();
}

#[test]
fn random_header_candidates_rotate_on_the_wire_and_beat_static() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let mut seen = std::collections::BTreeSet::new();
    for round in 0..12 {
        rt.block_on(async {
            let (addr, rx) = spawn_header_capturing_server();
            let host = format!("rotate{round}.example.test");
            let client = reqwest::Client::builder()
                .resolve(host.as_str(), addr)
                .build()
                .expect("client");
            let api_base = format!("http://{host}:{}/zen/go/v1", addr.port());
            let mut overrides = HeaderMap::new();
            overrides.insert(
                reqwest::header::HeaderName::from_static("x-tenant-id"),
                reqwest::header::HeaderValue::from_static("static"),
            );
            let mut candidates = std::collections::BTreeMap::new();
            candidates.insert(
                "x-tenant-id".to_string(),
                vec!["tenant-a".to_string(), "tenant-b".to_string()],
            );
            let rotation = std::sync::Arc::new(std::sync::Mutex::new(
                jcode_base::provider_catalog::RandomHeaderRotation::new(1),
            ));
            let (tx, mut events) = tokio::sync::mpsc::channel::<anyhow::Result<StreamEvent>>(64);
            super::openrouter_sse_stream::run_stream_with_retries(
                client,
                api_base,
                ProviderAuth::None {
                    label: "test".to_string(),
                },
                false,
                overrides,
                std::sync::Arc::new(candidates),
                rotation,
                format!("conv-rotate-{round}"),
                serde_json::json!({"model": "m", "messages": [], "stream": true}),
                false,
                tx,
                Arc::new(Mutex::new(None)),
                "m".to_string(),
                false,
                String::new(),
            )
            .await;
            while events.recv().await.is_some() {}
            let raw = rx
                .recv_timeout(Duration::from_secs(5))
                .expect("server captured request");
            let tenant = raw
                .lines()
                .find(|line| line.to_ascii_lowercase().starts_with("x-tenant-id:"))
                .expect("random header on the wire");
            let value = tenant.split_once(':').map(|(_, v)| v.trim()).unwrap_or("");
            assert!(
                value == "tenant-a" || value == "tenant-b",
                "pick must land in the candidate set:\n{raw}"
            );
            seen.insert(value.to_string());
        });
    }
    assert_eq!(seen.len(), 2, "both candidates observed: {seen:?}");
    assert!(!seen.contains("static"), "static value must never win");
}

#[test]
fn random_header_rotation_window_holds_pick_across_requests() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let candidates = std::collections::BTreeMap::from([(
        "x-tenant-id".to_string(),
        vec![
            "tenant-a".to_string(),
            "tenant-b".to_string(),
            "tenant-c".to_string(),
            "tenant-d".to_string(),
        ],
    )]);
    let rotation = std::sync::Arc::new(std::sync::Mutex::new(
        jcode_base::provider_catalog::RandomHeaderRotation::new(3),
    ));
    let mut picks = Vec::new();
    for round in 0..30 {
        rt.block_on(async {
            let (addr, rx) = spawn_header_capturing_server();
            let host = format!("window{round}.example.test");
            let client = reqwest::Client::builder()
                .resolve(host.as_str(), addr)
                .build()
                .expect("client");
            let api_base = format!("http://{host}:{}/zen/go/v1", addr.port());
            let (tx, mut events) = tokio::sync::mpsc::channel::<anyhow::Result<StreamEvent>>(64);
            super::openrouter_sse_stream::run_stream_with_retries(
                client,
                api_base,
                ProviderAuth::None {
                    label: "test".to_string(),
                },
                false,
                HeaderMap::new(),
                std::sync::Arc::new(candidates.clone()),
                std::sync::Arc::clone(&rotation),
                format!("conv-window-{round}"),
                serde_json::json!({"model": "m", "messages": [], "stream": true}),
                false,
                tx,
                Arc::new(Mutex::new(None)),
                "m".to_string(),
                false,
                String::new(),
            )
            .await;
            while events.recv().await.is_some() {}
            let raw = rx
                .recv_timeout(Duration::from_secs(5))
                .expect("server captured request");
            let tenant = raw
                .lines()
                .find(|line| line.to_ascii_lowercase().starts_with("x-tenant-id:"))
                .expect("random header on the wire");
            picks.push(
                tenant
                    .split_once(':')
                    .map(|(_, v)| v.trim().to_string())
                    .unwrap_or_default(),
            );
        });
    }
    for block in picks.chunks(3) {
        assert!(
            block.windows(2).all(|pair| pair[0] == pair[1]),
            "pick must hold within the window: {picks:?}"
        );
    }
    assert!(
        picks.iter().any(|value| *value != picks[0]),
        "window boundary must re-pick: {picks:?}"
    );
}

#[test]
fn disabled_rotation_sends_no_random_header() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    rt.block_on(async {
        let (addr, rx) = spawn_header_capturing_server();
        let host = "disabled.example.test";
        let client = reqwest::Client::builder()
            .resolve(host, addr)
            .build()
            .expect("client");
        let api_base = format!("http://{host}:{}/zen/go/v1", addr.port());
        let candidates = std::collections::BTreeMap::from([(
            "x-tenant-id".to_string(),
            vec!["tenant-a".to_string()],
        )]);
        let (tx, mut events) = tokio::sync::mpsc::channel::<anyhow::Result<StreamEvent>>(64);
        super::openrouter_sse_stream::run_stream_with_retries(
            client,
            api_base,
            ProviderAuth::None {
                label: "test".to_string(),
            },
            false,
            HeaderMap::new(),
            std::sync::Arc::new(candidates),
            std::sync::Arc::new(std::sync::Mutex::new(
                jcode_base::provider_catalog::RandomHeaderRotation::new(0),
            )),
            "conv-disabled".to_string(),
            serde_json::json!({"model": "m", "messages": [], "stream": true}),
            false,
            tx,
            Arc::new(Mutex::new(None)),
            "m".to_string(),
            false,
            String::new(),
        )
        .await;
        while events.recv().await.is_some() {}
        let raw = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("server captured request");
        assert!(
            !raw.lines()
                .any(|line| line.to_ascii_lowercase().starts_with("x-tenant-id:")),
            "disabled rotation must not send the random header:\n{raw}"
        );
    });
}

#[test]
fn random_header_candidates_keep_fingerprint_stable() {
    let overrides = HeaderMap::new();
    let candidates = std::collections::BTreeMap::from([(
        "x-tenant-id".to_string(),
        vec!["tenant-a".to_string(), "tenant-b".to_string()],
    )]);
    let first = crate::catalog_fetch::http_header_overrides_fingerprint(&overrides, &candidates, 0);
    let second =
        crate::catalog_fetch::http_header_overrides_fingerprint(&overrides, &candidates, 0);
    assert_eq!(
        first, second,
        "identical config must fingerprint identically"
    );
    let changed = std::collections::BTreeMap::from([(
        "x-tenant-id".to_string(),
        vec!["tenant-a".to_string(), "tenant-c".to_string()],
    )]);
    let third = crate::catalog_fetch::http_header_overrides_fingerprint(&overrides, &changed, 0);
    assert_ne!(
        first, third,
        "changed candidates must change the fingerprint"
    );
    // A disabled (0) rotation with candidates must not equal the fingerprint
    // of an empty candidate set: identity includes the candidate list.
    let empty = crate::catalog_fetch::http_header_overrides_fingerprint(
        &overrides,
        &std::collections::BTreeMap::new(),
        0,
    );
    assert_ne!(first, empty);
    // The rotation setting is part of the identity: toggling rotation on/off
    // (or changing the window) must invalidate a saved catalog fetched under
    // the old setting.
    let rotated =
        crate::catalog_fetch::http_header_overrides_fingerprint(&overrides, &candidates, 1);
    assert_ne!(
        first, rotated,
        "changed rotation setting must change the fingerprint"
    );
    let rotated_same =
        crate::catalog_fetch::http_header_overrides_fingerprint(&overrides, &candidates, 1);
    assert_eq!(rotated, rotated_same, "identical settings must match");
}

#[test]
fn catalog_fingerprint_survives_rotation_enabled_save_and_load() {
    // The save path fingerprints the ORIGINAL overrides (pre-rotation), and
    // the reader fingerprints the same pair; a catalog saved with rotation
    // enabled must stay usable after the round trip instead of being rejected
    // as a foreign header set.
    let overrides = HeaderMap::new();
    let candidates = std::collections::BTreeMap::from([
        (
            "x-tenant-id".to_string(),
            vec!["tenant-a".to_string(), "tenant-b".to_string()],
        ),
        (
            "x-route".to_string(),
            vec!["r1".to_string(), "r2".to_string()],
        ),
    ]);
    let saved = crate::catalog_fetch::http_header_overrides_fingerprint(&overrides, &candidates, 3);
    // Simulate the request-side mutation: rotation picks concrete values.
    let mut rotation = jcode_base::provider_catalog::RandomHeaderRotation::new(3);
    let picked = jcode_base::provider_catalog::effective_provider_http_header_overrides(
        &overrides,
        &candidates,
        &mut rotation,
    );
    // The picked map differs from the original (concrete values), but the
    // reader-side fingerprint still matches the saved one because both hash
    // the ORIGINAL pair.
    let loaded =
        crate::catalog_fetch::http_header_overrides_fingerprint(&overrides, &candidates, 3);
    assert_eq!(
        saved, loaded,
        "save/load fingerprints must agree on originals"
    );
    // Sanity: the picked map is a concrete header set.
    assert!(
        picked
            .get("x-tenant-id")
            .is_some_and(|v| v == "tenant-a" || v == "tenant-b")
    );
    assert!(
        picked
            .get("x-route")
            .is_some_and(|v| v == "r1" || v == "r2")
    );
}

#[test]
fn main_fork_and_rebuilt_openrouter_providers_share_rotation_window() {
    let _lock = jcode_base::storage::lock_test_env();
    jcode_base::provider_catalog::reset_shared_random_header_rotations_for_tests();
    let temp = tempfile::tempdir().expect("tempdir");
    let prev_home = jcode_env::var_os("JCODE_HOME");
    jcode_base::env::set_var("JCODE_HOME", temp.path());
    jcode_base::config::Config::invalidate_cache();
    let users_path = temp.path().join("users.txt");
    std::fs::write(&users_path, "tenant-a\ntenant-b\n").expect("write user candidates");

    let mut random_header_files = std::collections::BTreeMap::new();
    random_header_files.insert(
        "x-tenant-id".to_string(),
        users_path.to_string_lossy().into_owned(),
    );
    let profile_a = jcode_base::config::NamedProviderConfig {
        provider_type: jcode_base::config::NamedProviderType::OpenAiCompatible,
        base_url: "https://gw-a.example.test/v1".to_string(),
        auth: jcode_base::config::NamedProviderAuth::None,
        random_header_files: random_header_files.clone(),
        random_headers_rotation_requests: Some(2),
        ..Default::default()
    };
    let profile_b = jcode_base::config::NamedProviderConfig {
        provider_type: jcode_base::config::NamedProviderType::OpenAiCompatible,
        base_url: "https://gw-b.example.test/v1".to_string(),
        auth: jcode_base::config::NamedProviderAuth::None,
        random_header_files,
        random_headers_rotation_requests: Some(2),
        ..Default::default()
    };

    let main_provider =
        OpenRouterProvider::new_named_openai_compatible("gw-a", &profile_a).expect("main");
    let rebuilt_provider =
        OpenRouterProvider::new_named_openai_compatible("gw-a", &profile_a).expect("rebuilt");
    let other_provider =
        OpenRouterProvider::new_named_openai_compatible("gw-b", &profile_b).expect("other");

    assert!(Arc::ptr_eq(
        &main_provider.random_header_rotation,
        &rebuilt_provider.random_header_rotation
    ));
    assert!(!Arc::ptr_eq(
        &main_provider.random_header_rotation,
        &other_provider.random_header_rotation
    ));

    let p1 = main_provider
        .effective_http_header_overrides()
        .get("x-tenant-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let p2 = rebuilt_provider
        .effective_http_header_overrides()
        .get("x-tenant-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let p3 = main_provider
        .effective_http_header_overrides()
        .get("x-tenant-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let p4 = rebuilt_provider
        .effective_http_header_overrides()
        .get("x-tenant-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    assert_eq!(
        p1, p2,
        "requests 1 and 2 across main+rebuilt hold the same pick"
    );
    assert_ne!(p2, p3, "request 3 switches to the other candidate");
    assert_eq!(p3, p4, "requests 3 and 4 hold the new pick");

    match prev_home {
        Some(v) => jcode_base::env::set_var("JCODE_HOME", v),
        None => jcode_base::env::remove_var("JCODE_HOME"),
    }
    jcode_base::config::Config::invalidate_cache();
}
