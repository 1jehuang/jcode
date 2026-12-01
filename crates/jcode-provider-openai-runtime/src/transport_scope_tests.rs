//! Purpose: Prove native context consumers and Responses HTTP transport keep their creation endpoint.
//! Invariants: Delayed loopback SSE is drained after an environment change and new providers use the new endpoint.
//! Outbound module/file tree:
//! crates/jcode-provider-openai-runtime/src/transport_scope_tests.rs
//! ├── crates/jcode-base/src/env.rs
//! ├── crates/jcode-base/src/provider/models/catalog_metadata.rs
//! ├── crates/jcode-base/src/provider/models/model_catalog_state.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── crates/jcode-provider-openai-runtime/src/lib.rs
//! ├── crates/jcode-provider-openai-runtime/src/openai_provider_impl.rs
//! ├── crates/jcode-provider-openai-runtime/src/transport_scope.rs
//! ├── external: std [test]
//! ├── external: tempfile [test]
//! └── external: tokio [test]

use super::*;

#[tokio::test]
async fn pinned_endpoint_survives_environment_change_and_same_model_metadata() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let _lock = jcode_base::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let previous_home = std::env::var_os("JCODE_HOME");
    let previous_base = std::env::var_os("JCODE_OPENAI_API_BASE");
    struct Restore(Vec<(&'static str, Option<std::ffi::OsString>)>);
    impl Drop for Restore {
        fn drop(&mut self) {
            jcode_base::provider::models::reset_model_catalog_services_for_tests();
            for (name, value) in &self.0 {
                match value {
                    Some(value) => jcode_base::env::set_var(name, value),
                    None => jcode_base::env::remove_var(name),
                }
            }
        }
    }
    let _restore = Restore(vec![
        ("JCODE_HOME", previous_home),
        ("JCODE_OPENAI_API_BASE", previous_base),
    ]);
    jcode_base::env::set_var("JCODE_HOME", home.path());
    let a = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let b = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a_base = format!("http://{}/v1", a.local_addr().unwrap());
    let b_base = format!("http://{}/v1", b.local_addr().unwrap());
    let credentials = || CodexCredentials {
        access_token: "fixture-key".into(),
        refresh_token: String::new(),
        id_token: None,
        account_id: None,
        expires_at: None,
    };
    let model = "gpt-pinned-same-future-2099";
    jcode_base::env::set_var("JCODE_OPENAI_API_BASE", &a_base);
    let old = OpenAIProvider::new(credentials());
    *old.transport_mode.write().await = OpenAITransportMode::HTTPS;
    jcode_base::provider::populate_account_models_for_scope(
        &old.catalog_scope(),
        vec![model.into()],
    );
    old.set_model(model).unwrap();
    jcode_base::provider::populate_context_limits_for_scope(
        "openai",
        &old.catalog_scope(),
        HashMap::from([(model.into(), 123_456)]),
    );
    let old_scope = old.catalog_scope();
    let (started, start_rx) = tokio::sync::oneshot::channel();
    let (release, release_rx) = tokio::sync::oneshot::channel();
    async fn serve(
        listener: tokio::net::TcpListener,
        started: Option<tokio::sync::oneshot::Sender<()>>,
        release: Option<tokio::sync::oneshot::Receiver<()>>,
    ) {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut bytes = Vec::new();
        loop {
            let mut buffer = [0; 4096];
            let count = socket.read(&mut buffer).await.unwrap();
            assert!(count > 0);
            bytes.extend_from_slice(&buffer[..count]);
            if let Some(end) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&bytes[..end]);
                assert!(head.starts_with("POST /v1/responses "));
                let length = head
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length: ")?
                            .parse::<usize>()
                            .ok()
                    })
                    .unwrap();
                if bytes.len() >= end + 4 + length {
                    break;
                }
            }
        }
        if let Some(started) = started {
            let _ = started.send(());
        }
        if let Some(release) = release {
            release.await.unwrap();
        }
        let body = "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":7,\"output_tokens\":2}}}\n\n";
        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",body.len(),body).as_bytes()).await.unwrap();
    }
    let first_server = tokio::spawn(serve(a, Some(started), Some(release_rx)));
    let mut old_stream = old.complete(&[], &[], "fixture", None).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), start_rx)
        .await
        .unwrap()
        .unwrap();
    jcode_base::env::set_var("JCODE_OPENAI_API_BASE", &b_base);
    let new = OpenAIProvider::new(credentials());
    *new.transport_mode.write().await = OpenAITransportMode::HTTPS;
    jcode_base::provider::populate_account_models_for_scope(
        &new.catalog_scope(),
        vec![model.into()],
    );
    new.set_model(model).unwrap();
    jcode_base::provider::populate_context_limits_for_scope(
        "openai",
        &new.catalog_scope(),
        HashMap::from([(model.into(), 654_321)]),
    );
    assert_eq!(old.catalog_scope(), old_scope);
    assert_ne!(old.catalog_scope(), new.catalog_scope());
    assert_eq!(old.context_window(), 123_456);
    assert_eq!(old.fork_concrete().context_window(), 123_456);
    assert_eq!(new.context_window(), 654_321);
    release.send(()).unwrap();
    while let Some(event) = old_stream.next().await {
        event.unwrap();
    }
    first_server.await.unwrap();
    let second_server = tokio::spawn(serve(b, None, None));
    let mut stream = new.complete(&[], &[], "fixture", None).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(event) = stream.next().await {
            event.unwrap();
        }
    })
    .await
    .unwrap();
    second_server.await.unwrap();
    transport_scope::with_api_base(old.api_base.clone(), async {
        assert!(
            OpenAIProvider::responses_ws_url(&credentials())
                .starts_with(&a_base.replace("http://", "ws://"))
        );
    })
    .await;
}
