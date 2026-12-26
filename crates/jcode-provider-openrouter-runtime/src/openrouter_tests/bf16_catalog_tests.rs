use super::*;

/// Mirrors the live `GET https://api.bf16.ai/v1/models` response schema.
const BF16_MODELS_BODY: &str = r#"{
    "object": "list",
    "data": [
        {
            "id": "bf16/auto",
            "object": "model",
            "created": 1793491200,
            "owned_by": "bf16",
            "name": "Smart Router (Balanced)",
            "context_length": 1048576,
            "context_window": 1048576,
            "max_output_tokens": 131072,
            "input_modalities": ["text", "image"],
            "output_modalities": ["text"]
        },
        {
            "id": "deepseek/deepseek-v4.1-flash-uncensored",
            "object": "model",
            "created": 1794506642,
            "owned_by": "deepseek",
            "name": "DeepSeek V4.1 Flash 1214 (Uncensored)",
            "context_length": 1048576,
            "context_window": 1048576,
            "max_output_tokens": 131072,
            "architecture": {
                "input_modalities": ["text", "image"],
                "output_modalities": ["text"]
            },
            "pricing": {
                "prompt": "0.00000014",
                "completion": "0.00000055",
                "input_cache_read": "0.000000045"
            }
        },
        {
            "id": "qwen/qwen4-35b-a3b-uncensored",
            "object": "model",
            "created": 1794506642,
            "owned_by": "qwen",
            "name": "Qwen4 35B-A3B (Uncensored)",
            "context_length": 1048576,
            "context_window": 1048576,
            "max_output_tokens": 131072,
            "architecture": {
                "input_modalities": ["text", "image"],
                "output_modalities": ["text"]
            },
            "pricing": {
                "prompt": "0.000000058",
                "completion": "0.00000034",
                "input_cache_read": "0.00000002"
            }
        }
    ]
}"#;

const BF16_FUTURE_MODELS_BODY: &str = r#"{
    "object": "list",
    "data": [
        {
            "id": "deepseek/deepseek-v4.1-flash-uncensored",
            "object": "model",
            "created": 1794506642,
            "owned_by": "deepseek",
            "name": "DeepSeek V4.1 Flash 1214 (Uncensored)",
            "context_length": 1048576,
            "context_window": 1048576,
            "max_output_tokens": 131072,
            "architecture": {
                "input_modalities": ["text", "image"],
                "output_modalities": ["text"]
            },
            "pricing": {
                "prompt": "0.00000014",
                "completion": "0.00000055",
                "input_cache_read": "0.000000045"
            }
        },
        {
            "id": "deepseek/deepseek-v9-future-uncensored",
            "object": "model",
            "created": 1999999999,
            "owned_by": "deepseek",
            "name": "DeepSeek V9 Future (Uncensored)",
            "context_length": 2097152,
            "context_window": 2097152,
            "max_output_tokens": 131072,
            "architecture": {
                "input_modalities": ["text", "image"],
                "output_modalities": ["text"]
            },
            "pricing": {
                "prompt": "0.0000002",
                "completion": "0.0000008",
                "input_cache_read": "0.00000005"
            }
        }
    ]
}"#;

#[test]
fn env_applied_bf16_profile_starts_on_bf16_default_model_with_1m_context() {
    let _lock = ENV_LOCK.lock();
    let _clean = isolate_openrouter_autodetect_env();
    let temp = TempDir::new().expect("create temp home");
    let _jcode_home = EnvVarGuard::set("JCODE_HOME", temp.path());
    let _home = EnvVarGuard::set("HOME", temp.path());
    let _appdata = EnvVarGuard::set("APPDATA", temp.path().join("AppData").join("Roaming"));
    let _base = EnvVarGuard::set("JCODE_OPENROUTER_API_BASE", "https://api.bf16.ai/v1");
    let _key_name = EnvVarGuard::set("JCODE_OPENROUTER_API_KEY_NAME", "BF16_API_KEY");
    let _env_file = EnvVarGuard::set("JCODE_OPENROUTER_ENV_FILE", "bf16.env");
    let _api_key = EnvVarGuard::set("BF16_API_KEY", "test-bf16-key");
    let _namespace = EnvVarGuard::set("JCODE_OPENROUTER_CACHE_NAMESPACE", "bf16");
    let _catalog = EnvVarGuard::set("JCODE_OPENROUTER_MODEL_CATALOG", "0");

    let provider = OpenRouterProvider::new().expect("bf16 provider");

    assert_eq!(provider.model(), "deepseek/deepseek-v4.1-flash-uncensored");
    assert_eq!(provider.context_window(), 1_000_000);
}

#[test]
fn bf16_discovers_future_models_on_forced_refresh_and_keeps_last_good_catalog() {
    let _lock = ENV_LOCK.lock();
    let _clean = isolate_openrouter_autodetect_env();
    let temp = TempDir::new().expect("create temp home");
    let _jcode_home = EnvVarGuard::set("JCODE_HOME", temp.path());
    let _home = EnvVarGuard::set("HOME", temp.path());
    let _appdata = EnvVarGuard::set("APPDATA", temp.path().join("AppData").join("Roaming"));
    let _api_key = EnvVarGuard::set("BF16_API_KEY", "test-bf16-key");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");

    let (api_base, request_rx) = spawn_single_response_models_server(BF16_MODELS_BODY);
    let mut provider = OpenRouterProvider::new_openai_compatible_profile_runtime(
        jcode_base::provider_catalog::BF16_PROFILE,
    )
    .expect("bf16 profile runtime");
    provider.api_base = api_base;

    let initial = rt
        .block_on(provider.refresh_models())
        .expect("initial bf16 catalog refresh");
    let request = request_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("capture bf16 catalog request");
    assert!(
        request.starts_with("GET /v1/models "),
        "unexpected catalog request: {request}"
    );
    let default_entry = initial
        .iter()
        .find(|model| model.id == "deepseek/deepseek-v4.1-flash-uncensored")
        .expect("default bf16 model in initial catalog");
    assert_eq!(default_entry.context_length, Some(1_048_576));
    assert_eq!(default_entry.pricing.prompt.as_deref(), Some("0.00000014"));
    assert_eq!(
        default_entry.pricing.completion.as_deref(),
        Some("0.00000055")
    );
    assert_eq!(
        default_entry.pricing.input_cache_read.as_deref(),
        Some("0.000000045")
    );
    assert!(default_entry.input.iter().any(|m| m == "image"));

    // Forced refresh must bypass the fresh cache and discover a future model
    // absent from all static fallbacks.
    let (future_base, _future_rx) = spawn_single_response_models_server(BF16_FUTURE_MODELS_BODY);
    provider.api_base = future_base;
    let fetched = rt
        .block_on(provider.refresh_models())
        .expect("forced refresh of bf16 catalog");
    assert!(
        fetched
            .iter()
            .any(|model| model.id == "deepseek/deepseek-v9-future-uncensored"),
        "forced refresh should return the newly added bf16 model: {fetched:?}"
    );
    assert!(
        provider
            .available_models_display()
            .iter()
            .any(|model| model == "deepseek/deepseek-v9-future-uncensored"),
        "new bf16 model should appear in switching list"
    );
    assert!(
        provider
            .model_routes()
            .iter()
            .any(|route| route.model == "deepseek/deepseek-v9-future-uncensored"),
        "new bf16 model should have a picker route"
    );

    // A malformed response must fail and preserve the last good catalog.
    let (bad_base, _bad_rx) = spawn_single_response_models_server("not-json");
    provider.api_base = bad_base;
    assert!(rt.block_on(provider.refresh_models()).is_err());
    assert!(
        provider
            .available_models_display()
            .iter()
            .any(|model| model == "deepseek/deepseek-v9-future-uncensored"),
        "malformed response must preserve last good bf16 catalog"
    );

    // A network error must also preserve the last good catalog.
    let dead = TcpListener::bind("127.0.0.1:0").expect("bind closed port");
    let dead_addr = dead.local_addr().expect("closed port addr");
    drop(dead);
    provider.api_base = format!("http://{dead_addr}/v1");
    assert!(rt.block_on(provider.refresh_models()).is_err());
    assert!(
        provider
            .available_models_display()
            .iter()
            .any(|model| model == "deepseek/deepseek-v9-future-uncensored"),
        "network failure must preserve last good bf16 catalog"
    );
    provider
        .set_model("deepseek/deepseek-v9-future-uncensored")
        .expect("discovered bf16 model should remain selectable");
    assert_eq!(provider.model(), "deepseek/deepseek-v9-future-uncensored");
    assert_eq!(provider.context_window(), 2_097_152);
}
