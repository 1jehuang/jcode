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

async fn fixture() -> (CopilotApiProvider, TcpListener) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut provider = CopilotApiProvider::new_with_token("fixture".into());
    provider.api_base = format!("http://{}", listener.local_addr().unwrap());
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
        CopilotApiProvider::persist_catalog(
            &[
                "claude-opus-4.6".into(),
                "claude-opus-4.6-fast".into(),
                "warm-start-2099".into(),
            ],
            &Default::default(),
        );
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
            let persisted = CopilotApiProvider::load_persisted_catalog().unwrap();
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
        CopilotApiProvider::persist_catalog(
            &[previous.into(), DEFAULT_MODEL.into()],
            &Default::default(),
        );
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
fn live_catalog_limits_drive_context_window_and_output_cap_and_survive_restart() {
    sandbox(async {
        let (provider, listener) = fixture().await;
        // Unique ids: the context-limit cache is process-global.
        let catalog = r#"{"data":[
            {"id":"limits-prompt-2099","model_picker_enabled":true,
             "capabilities":{"limits":{"max_context_window_tokens":400000,
                 "max_prompt_tokens":272000,"max_output_tokens":16000}}},
            {"id":"limits-window-2099","model_picker_enabled":true,
             "capabilities":{"limits":{"max_context_window_tokens":64000}}},
            {"id":"limits-none-2099","model_picker_enabled":true}
        ]}"#;
        let (result, _) = tokio::join!(
            provider.refresh_model_catalog(),
            reply(&listener, "GET /models", "200 OK", catalog)
        );
        result.unwrap();

        // The enforced prompt budget wins over the larger advertised window.
        provider.set_model("limits-prompt-2099").unwrap();
        assert_eq!(provider.context_window(), 272_000);
        assert_eq!(provider.max_output_tokens("limits-prompt-2099"), 16_000);
        // The window is used when no prompt cap is reported.
        provider.set_model("limits-window-2099").unwrap();
        assert_eq!(provider.context_window(), 64_000);
        assert_eq!(provider.max_output_tokens("limits-window-2099"), 32_768);
        // Unreported models keep the static fallback.
        provider.set_model("limits-none-2099").unwrap();
        assert_eq!(provider.context_window(), 128_000);

        let payload = provider.canonical_payload("limits-prompt-2099", false, &[], &[], "");
        let parameter = CopilotApiProvider::max_token_parameter_for_model("limits-prompt-2099");
        assert_eq!(payload[parameter], 16_000);

        // A warm start restores the reported limits from the persisted catalog.
        let persisted = CopilotApiProvider::load_persisted_catalog().unwrap();
        assert_eq!(
            persisted.limits.context.get("limits-prompt-2099"),
            Some(&272_000)
        );
        assert_eq!(
            persisted.limits.output_limit("limits-prompt-2099"),
            Some(16_000)
        );

        // A later refresh replaces earlier limits: a changed limit updates and a
        // limit Copilot stops reporting falls back to the static table.
        let refreshed = r#"{"data":[
            {"id":"limits-prompt-2099","model_picker_enabled":true,
             "capabilities":{"limits":{"max_prompt_tokens":200000}}},
            {"id":"limits-window-2099","model_picker_enabled":true}
        ]}"#;
        let (result, _) = tokio::join!(
            provider.refresh_model_catalog(),
            reply(&listener, "GET /models", "200 OK", refreshed)
        );
        result.unwrap();
        provider.set_model("limits-prompt-2099").unwrap();
        assert_eq!(provider.context_window(), 200_000);
        assert_eq!(provider.max_output_tokens("limits-prompt-2099"), 32_768);
        provider.set_model("limits-window-2099").unwrap();
        assert_eq!(provider.context_window(), 128_000);

        // An empty report clears every Copilot entry.
        let unreported = r#"{"data":[{"id":"limits-prompt-2099","model_picker_enabled":true}]}"#;
        let (result, _) = tokio::join!(
            provider.refresh_model_catalog(),
            reply(&listener, "GET /models", "200 OK", unreported)
        );
        result.unwrap();
        provider.set_model("limits-prompt-2099").unwrap();
        assert_eq!(provider.context_window(), 128_000);
    });
}

#[test]
fn retired_env_pin_fails_before_post_without_silently_replacing_the_pin() {
    sandbox(async {
        CopilotApiProvider::persist_catalog(&["claude-opus-4.6".into()], &Default::default());
        assert!(CopilotApiProvider::load_persisted_catalog().is_none());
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
