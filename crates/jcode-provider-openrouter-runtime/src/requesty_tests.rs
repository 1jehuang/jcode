//! Requesty: live catalog discovery and prompt cache breakpoints.

use super::*;

// Trimmed from live router.requesty.ai/v1/models entries. Both models have a
// cache read price, but only the second has a cache write price.
const READ_ONLY_CACHE: &str = r#"{"id":"openai/gpt-5.4","object":"model","context_window":1050000,"input_price":0.0000025,"cached_price":2.5e-7,"output_price":0.000015,"pricing":[{"prompt_tokens_threshold":0,"input_price":0.0000025,"cached_price":2.5e-7,"output_price":0.000015}],"supports_caching":true}"#;
const FUTURE_MODEL: &str = r#"{"id":"anthropic/claude-future-97","object":"model","context_window":1000000,"input_price":0.000002,"caching_price":0.0000025,"cached_price":1e-7,"output_price":0.00001,"pricing":[{"prompt_tokens_threshold":0,"input_price":0.000002,"caching_price":0.0000025,"cached_price":1e-7,"output_price":0.00001}],"supports_caching":true}"#;

#[tokio::test]
async fn discovers_future_models_and_marks_only_models_that_accept_breakpoints() {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    let _lock = ENV_LOCK.lock();
    let _env = isolate_openrouter_autodetect_env();
    let home = TempDir::new().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path());
    let _namespace = EnvVarGuard::set("JCODE_OPENROUTER_CACHE_NAMESPACE", "requesty");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider = OpenRouterProvider {
        client: Client::builder().no_proxy().build().unwrap(),
        api_base: format!("http://{}/v1", listener.local_addr().unwrap()),
        profile_id: Some("requesty".into()),
        ..make_custom_compatible_provider()
    };

    let serve = async {
        let first = format!(r#"{{"object":"list","data":[{READ_ONLY_CACHE}]}}"#);
        let second = format!(r#"{{"object":"list","data":[{READ_ONLY_CACHE},{FUTURE_MODEL}]}}"#);
        let reply_stream = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        // `Some(breakpoint)` is a chat request, `None` a catalog request.
        for (breakpoint, body) in [
            (None, first.as_str()),
            (None, second.as_str()),
            (None, "{}"),
            (Some(false), reply_stream),
            (Some(true), reply_stream),
        ] {
            let (socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(socket);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert_ne!(reader.read_line(&mut headers).await.unwrap(), 0);
            }
            let (request_line, kind) = match breakpoint {
                Some(_) => ("POST /v1/chat/completions HTTP/1.1", "text/event-stream"),
                None => ("GET /v1/models HTTP/1.1", "application/json"),
            };
            assert_eq!(headers.lines().next().unwrap(), request_line);
            if let Some(breakpoint) = breakpoint {
                let length = headers
                    .to_ascii_lowercase()
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: ").map(str::to_owned))
                    .unwrap();
                let mut data = vec![0; length.parse().unwrap()];
                reader.read_exact(&mut data).await.unwrap();
                let request = String::from_utf8(data).unwrap();
                assert_eq!(request.contains("cache_control"), breakpoint, "{request}");
            }
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            reader.get_mut().write_all(reply.as_bytes()).await.unwrap();
        }
    };
    let run = async {
        provider.prefetch_models().await.unwrap();
        let future = "anthropic/claude-future-97".to_string();
        assert!(!provider.available_models_for_switching().contains(&future));
        // An explicit refresh bypasses the fresh cache, and a malformed
        // response afterwards keeps the last good catalog.
        provider.refresh_model_catalog().await.unwrap();
        assert!(provider.refresh_model_catalog().await.is_err());
        assert!(provider.available_models_for_switching().contains(&future));
        assert!(provider.model_routes().iter().any(|route| {
            route.model == future
                && route.available
                && route.api_method == "openai-compatible:requesty"
        }));
        for model in ["openai/gpt-5.4", future.as_str()] {
            provider.set_model(model).unwrap();
            let events = provider
                .complete(&[Message::user("test")], &[], "", None)
                .await
                .unwrap()
                .collect::<Vec<_>>()
                .await;
            assert!(events.iter().all(Result::is_ok), "{model}: {events:?}");
        }
    };
    tokio::time::timeout(Duration::from_secs(10), futures::future::join(serve, run))
        .await
        .unwrap();
}
