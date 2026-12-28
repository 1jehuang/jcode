use super::*;
use futures::StreamExt;
use std::io::{Read, Write};

fn serve(responses: Vec<(&'static str, String)>) -> (String, std::thread::JoinHandle<Vec<String>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let worker = std::thread::spawn(move || {
        responses.into_iter().map(|(content_type, body)| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(std::time::Instant::now() < deadline, "Missing fixture request");
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(error) => panic!("Fixture accept failed: {error}"),
                }
            };
            // macOS sockets inherit the listener's nonblocking mode.
            socket.set_nonblocking(false).unwrap();
            socket.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
            let mut bytes = Vec::new();
            loop {
                let mut chunk = [0; 4096];
                let count = socket.read(&mut chunk).unwrap();
                assert!(count > 0);
                bytes.extend_from_slice(&chunk[..count]);
                if let Some(headers_end) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&bytes[..headers_end]);
                    let length = headers.lines().find_map(|line| {
                        let (key, value) = line.split_once(':')?;
                        key.eq_ignore_ascii_case("content-length").then(|| value.trim().parse::<usize>().unwrap())
                    }).unwrap_or(0);
                    if bytes.len() >= headers_end + 4 + length { break; }
                }
            }
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            String::from_utf8(bytes).unwrap()
        }).collect()
    });
    (base, worker)
}

struct HomeGuard {
    _directory: tempfile::TempDir,
    previous: Vec<(&'static str, Option<std::ffi::OsString>)>,
}
impl HomeGuard {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let keys = [
            "JCODE_COPILOT_MODEL",
            "JCODE_COPILOT_PREFETCH_STARTUP_GRACE_MS",
            "JCODE_HOME",
            "JCODE_GLOBAL_HOME",
            "COPILOT_GITHUB_TOKEN",
            "GH_TOKEN",
            "GITHUB_TOKEN",
        ];
        let previous = keys
            .into_iter()
            .map(|key| (key, jcode_env::var_os(key)))
            .collect();
        for key in keys {
            jcode_base::env::remove_var(key);
        }
        jcode_base::env::set_var("JCODE_HOME", directory.path());
        jcode_base::env::set_var("JCODE_GLOBAL_HOME", directory.path().join("global"));
        jcode_base::config::Config::invalidate_cache();
        jcode_base::auth::AuthStatus::invalidate_cache();
        Self {
            _directory: directory,
            previous,
        }
    }
}
impl Drop for HomeGuard {
    fn drop(&mut self) {
        for (key, value) in self.previous.drain(..) {
            match value {
                Some(value) => jcode_base::env::set_var(key, value),
                None => jcode_base::env::remove_var(key),
            }
        }
        jcode_base::config::Config::invalidate_cache();
        jcode_base::auth::AuthStatus::invalidate_cache();
    }
}

#[test]
fn captured_host_survives_reload_fork_refresh_and_future_model_requests() {
    let _lock = jcode_base::storage::lock_test_env();
    let _home = HomeGuard::new();
    let token =
        |value| json!({"token": value, "expires_at": Utc::now().timestamp() + 3600}).to_string();
    let model = |id| json!({"data":[{"id":id,"model_picker_enabled":true}]}).to_string();
    let (base, worker) = serve(vec![
        ("application/json", token("loopback-bearer-one")),
        ("application/json", model("arbitrary-future-2099")),
        ("application/json", model("arbitrary-future-2100")),
        ("application/json", "{\"unexpected\":[]}".into()),
        ("application/json", token("loopback-bearer-two")),
        ("text/event-stream", "data: {\"choices\":[{\"delta\":{\"content\":\"fixture answer\"}}]}\n\ndata: [DONE]\n\n".into()),
    ]);
    let mut endpoints =
        copilot_auth::CopilotEndpoints::from_enterprise_url(Some("one.ghe.com")).unwrap();
    endpoints.api_base = base.clone();
    endpoints.token_url = format!("{base}/captured/token");
    let mut provider =
        CopilotApiProvider::with_endpoints("gho_loopback_fixture".into(), endpoints.clone());
    provider.client = reqwest::Client::builder().no_proxy().build().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        provider.refresh_model_catalog().await.unwrap();
        assert_eq!(
            provider.available_models_for_switching(),
            ["arbitrary-future-2099"]
        );
        assert_eq!(provider.model(), "arbitrary-future-2099");
        assert!(
            provider
                .model_routes()
                .iter()
                .any(|route| route.model == "arbitrary-future-2099")
        );
        provider.refresh_model_catalog().await.unwrap();
        assert_eq!(
            provider.available_models_display(),
            ["arbitrary-future-2100"]
        );
        assert!(provider.refresh_model_catalog().await.is_err());
        assert_eq!(
            provider.available_models_display(),
            ["arbitrary-future-2100"]
        );
        let cached = CopilotApiProvider::with_endpoints("unused_fixture".into(), endpoints.clone());
        assert_eq!(cached.available_models_display(), ["arbitrary-future-2100"]);
        let mut other_endpoint = endpoints.clone();
        other_endpoint.api_base = format!("{base}/different-endpoint");
        let other = CopilotApiProvider::with_endpoints("unused_fixture".into(), other_endpoint);
        assert_ne!(
            other.persisted_catalog_path().unwrap(),
            provider.persisted_catalog_path().unwrap()
        );
        assert!(
            !other
                .available_models_display()
                .contains(&"arbitrary-future-2100".into())
        );
        let mut config = jcode_base::config::Config::default();
        config.provider.copilot_enterprise_url = Some("two.ghe.com".into());
        config.save().unwrap();
        *provider.bearer_token.write().await = None;
        let fork = provider.fork();
        let mut stream = fork.complete(&[], &[], "fixture", None).await.unwrap();
        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            events.push(event.unwrap());
        }
        assert!(!events.is_empty());
        assert_eq!(fork.model(), "arbitrary-future-2100");
    });
    let requests = worker.join().unwrap();
    assert_eq!(requests.len(), 6);
    assert!(requests[0].starts_with("GET /captured/token "));
    for request in &requests[1..4] {
        assert!(request.starts_with("GET /models "));
    }
    assert!(requests[4].starts_with("GET /captured/token "));
    assert!(requests[5].starts_with("POST /chat/completions "));
    assert!(
        requests[5]
            .to_ascii_lowercase()
            .contains("authorization: bearer loopback-bearer-two")
    );
    assert!(requests[5].contains("arbitrary-future-2100"));
}

#[test]
fn catalog_provenance_rejects_another_endpoint_and_unscoped_enterprise_data() {
    let _lock = jcode_base::storage::lock_test_env();
    let _home = HomeGuard::new();
    let endpoints =
        copilot_auth::CopilotEndpoints::from_enterprise_url(Some("one.ghe.com")).unwrap();
    let provider = CopilotApiProvider::with_endpoints("fixture".into(), endpoints);
    let path = provider.persisted_catalog_path().unwrap();
    for api_base in [None, Some("https://copilot-api.two.ghe.com")] {
        jcode_base::storage::write_json(&path, &json!({"models":["foreign-model"],"fetched_at_rfc3339":"fixture", "api_base":api_base})).unwrap();
        assert!(provider.load_persisted_catalog().is_none());
    }
    let public = CopilotApiProvider::with_endpoints(
        "fixture".into(),
        copilot_auth::CopilotEndpoints::from_enterprise_url(None).unwrap(),
    );
    jcode_base::storage::write_json(
        &public.persisted_catalog_path().unwrap(),
        &json!({"models":["legacy-public-model"],"fetched_at_rfc3339":"fixture"}),
    )
    .unwrap();
    assert_eq!(
        public.load_persisted_catalog().unwrap().models,
        ["legacy-public-model"]
    );
}

#[test]
fn auth_refresh_and_fork_keep_an_explicit_default_model_for_the_actual_request() {
    let _lock = jcode_base::storage::lock_test_env();
    let _home = HomeGuard::new();
    let catalog = json!({"data":[
        {"id":DEFAULT_MODEL,"model_picker_enabled":true},
        {"id":"claude-opus-4.6","model_picker_enabled":true}
    ]})
    .to_string();
    let (base,worker) = serve(vec![
        ("application/json",json!({"token":"loopback-manual-bearer","expires_at":Utc::now().timestamp()+3600}).to_string()),
        ("application/json",catalog.clone()),("application/json",catalog),
        ("text/event-stream","data: {\"choices\":[{\"delta\":{\"content\":\"manual-model-fixture\"}}]}\n\ndata: [DONE]\n\n".into()),
    ]);
    let mut endpoints =
        copilot_auth::CopilotEndpoints::from_enterprise_url(Some("manual.ghe.com")).unwrap();
    endpoints.api_base = base.clone();
    endpoints.token_url = format!("{base}/token");
    let mut provider = CopilotApiProvider::with_endpoints("gho_manual_fixture".into(), endpoints);
    provider.client = reqwest::Client::builder().no_proxy().build().unwrap();
    provider.created_at = std::time::Instant::now() - std::time::Duration::from_secs(10);
    provider.set_model(DEFAULT_MODEL).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let after_prefetch = runtime.block_on(async {
        provider.prefetch_models().await.unwrap();
        let selected = provider.model();
        let fork = provider.fork();
        fork.refresh_model_catalog().await.unwrap();
        let mut stream = fork.complete(&[], &[], "fixture", None).await.unwrap();
        while let Some(event) = stream.next().await {
            event.unwrap();
        }
        selected
    });
    let requests = worker.join().unwrap();
    assert_eq!(
        after_prefetch, DEFAULT_MODEL,
        "auth catalog refresh replaced the explicit selection"
    );
    assert_eq!(provider.model(), DEFAULT_MODEL);
    assert!(
        requests[3].contains(&format!("\"model\":\"{DEFAULT_MODEL}\"")),
        "fork request must retain the selected model"
    );
}
