use super::*;
use futures::StreamExt;
use jcode_env::EnvVarGuard;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

fn sandbox(test: impl Future<Output = ()>) {
    let _lock = jcode_base::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("HOME", home.path());
    let _jcode = EnvVarGuard::set("JCODE_HOME", home.path().join(".jcode"));
    let _pin = EnvVarGuard::remove("JCODE_COPILOT_MODEL");
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            tokio::time::timeout(std::time::Duration::from_secs(5), test)
                .await
                .expect("expected a single local request, not a retry")
        });
}

/// The catalog cache is scoped to the public endpoint by default.
fn public_catalog() -> CopilotApiProvider {
    CopilotApiProvider::new_with_token("fixture".into()).unwrap()
}

async fn fixture() -> (CopilotApiProvider, TcpListener) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut provider = CopilotApiProvider::new_with_token("fixture".into()).unwrap();
    provider.endpoints.api_base = format!("http://{}", listener.local_addr().unwrap());
    provider.client = reqwest::Client::builder().no_proxy().build().unwrap();
    *provider.bearer_token.write().await = Some(copilot_auth::CopilotApiToken {
        token: "fixture".into(),
        expires_at: i64::MAX,
    });
    provider.complete_init_without_tier_detection();
    (provider, listener)
}

async fn reply(listener: &TcpListener, route: &str, status: &str, body: &str) -> Vec<u8> {
    let mut socket = BufReader::new(listener.accept().await.unwrap().0);
    let mut line = String::new();
    socket.read_line(&mut line).await.unwrap();
    assert!(line.starts_with(&format!("{route} ")), "{line}");
    let mut len = 0;
    loop {
        line.clear();
        assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            len = value.trim().parse().unwrap();
        }
    }
    let mut request = vec![0; len];
    socket.read_exact(&mut request).await.unwrap();
    let response = format!(
        "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    socket
        .get_mut()
        .write_all(response.as_bytes())
        .await
        .unwrap();
    request
}

#[test]
fn refresh_replaces_filtered_legacy_cache_with_live_picker_ids_and_preserves_pins() {
    sandbox(async {
        public_catalog().persist_catalog(&[
            "claude-opus-4.6".into(),
            "claude-opus-4.6-fast".into(),
            "warm-start-2099".into(),
        ]);
        let (provider, listener) = fixture().await;
        assert_eq!(provider.model(), "warm-start-2099");
        assert_eq!(
            provider.available_models_for_switching(),
            ["warm-start-2099"]
        );
        let automatic = provider.fork();
        let pinned = provider.fork();
        pinned.set_model(DEFAULT_MODEL).unwrap();
        let stale = jcode_provider_core::RouteSelection::from_model_route(
            &jcode_base::provider::build_copilot_route("claude-opus-4.6", true, ""),
        );
        automatic.set_onboarding_route(&stale).unwrap();
        pinned.set_onboarding_route(&stale).unwrap();
        assert_eq!(automatic.model(), "warm-start-2099");
        assert!(automatic.automatic_model_fallback());
        assert!(!pinned.automatic_model_fallback());
        let resumed = automatic.fork();
        resumed.set_model(&automatic.model()).unwrap();
        assert!(!resumed.automatic_model_fallback());
        resumed.set_automatic_model_fallback_for(&automatic.model(), Some("copilot"));
        assert!(resumed.automatic_model_fallback());

        let catalog = r#"{"data":[
            {"id":"claude-opus-4.6","model_picker_enabled":true},
            {"id":"claude-opus-99.1","model_picker_enabled":false},
            {"id":"claude-sonnet-4.6"},
            {"id":"future-brand-2099.7","model_picker_enabled":true,"capabilities":{"type":"chat"}}
        ]}"#;
        let (result, _) = tokio::join!(
            provider.refresh_model_catalog(),
            reply(&listener, "GET /models", "200 OK", catalog)
        );
        result.unwrap();
        assert_eq!(automatic.model(), "future-brand-2099.7");
        assert_eq!(resumed.model(), "future-brand-2099.7");
        assert_eq!(pinned.model(), DEFAULT_MODEL);
        assert_eq!(
            pinned.available_models_for_switching(),
            ["future-brand-2099.7"]
        );
        let routes = provider.model_routes();
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].model, "future-brand-2099.7");
        assert_eq!(routes[0].api_method, "copilot");
        assert!(routes[0].available);

        for failed in [
            r#"{"data":[]}"#,
            r#"{"data":[{"id":"hidden","model_picker_enabled":false}]}"#,
            "malformed",
        ] {
            let (result, _) = tokio::join!(
                provider.refresh_model_catalog(),
                reply(&listener, "GET /models", "200 OK", failed)
            );
            assert!(result.is_err());
            assert_eq!(provider.model(), "future-brand-2099.7");
            assert_eq!(provider.available_models_display(), ["future-brand-2099.7"]);
            let persisted = provider.load_persisted_catalog().unwrap();
            assert_eq!(persisted.models, ["future-brand-2099.7"]);
        }

        // A new retirement is a model error, not authorization to replay or rotate.
        let mut stream = provider.complete(&[], &[], "", None).await.unwrap();
        let rejection =
            r#"{"error":{"code":"model_deprecated","message":"This model has been retired."}}"#;
        let post = reply(
            &listener,
            "POST /chat/completions",
            "400 Bad Request",
            rejection,
        )
        .await;
        assert_eq!(
            serde_json::from_slice::<Value>(&post).unwrap()["model"],
            "future-brand-2099.7"
        );
        let message = stream.next().await.unwrap().unwrap_err().to_string();
        for needle in [
            "model_deprecated",
            "future-brand-2099.7",
            "/refresh-model-list",
            "/model",
        ] {
            assert!(message.contains(needle), "{message}");
        }
        assert!(stream.next().await.is_none());
    });
}

#[test]
fn onboarding_tracks_new_releases_but_in_use_and_restored_conversations_do_not() {
    sandbox(async {
        let previous = "claude-opus-5.5";
        public_catalog().persist_catalog(&[previous.into(), DEFAULT_MODEL.into()]);
        let (provider, listener) = fixture().await;
        let suggestion = jcode_provider_core::RouteSelection::from_model_route(
            &jcode_base::provider::build_copilot_route(DEFAULT_MODEL, true, ""),
        );
        provider.set_onboarding_route(&suggestion).unwrap();
        assert_eq!(provider.model(), previous);
        let fresh = provider.fork();
        let pinned = provider.fork();
        pinned.set_model(previous).unwrap();
        let restored = pinned.fork();
        restored.set_automatic_model_fallback_for(previous, Some("copilot"));
        assert_eq!(provider.model_for_request(), previous);
        let catalog = r#"{"data":[
            {"id":"claude-opus-5.5","model_picker_enabled":true},
            {"id":"claude-sonnet-4.6","model_picker_enabled":true},
            {"id":"claude-opus-99.10","model_picker_enabled":true},
            {"id":"claude-opus-100","model_picker_enabled":false},
            {"id":"claude-opus-101-fast","model_picker_enabled":true}
        ]}"#;
        let (result, _) = tokio::join!(
            provider.refresh_model_catalog(),
            reply(&listener, "GET /models", "200 OK", catalog)
        );
        result.unwrap();
        assert_eq!(fresh.model(), "claude-opus-99.10");
        assert_eq!(provider.model(), previous);
        assert_eq!(restored.model(), previous);
        assert!(restored.automatic_model_fallback());
        assert_eq!(pinned.model(), previous);
        assert!(!pinned.automatic_model_fallback());
    });
}

#[test]
fn retired_env_pin_fails_before_post_without_silently_replacing_the_pin() {
    sandbox(async {
        public_catalog().persist_catalog(&["claude-opus-4.6".into()]);
        assert!(public_catalog().load_persisted_catalog().is_none());
        let _pin = EnvVarGuard::set("JCODE_COPILOT_MODEL", "copilot:claude-opus-4.6");
        let (provider, _listener) = fixture().await;
        let error = provider.complete(&[], &[], "", None).await.err().unwrap();
        assert!(error.to_string().contains("JCODE_COPILOT_MODEL"));
        assert_eq!(provider.model(), "claude-opus-4.6");
        assert!(
            !provider
                .available_models_display()
                .contains(&provider.model())
        );
        assert_eq!(
            provider
                .user_turn_count
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
    });
}
