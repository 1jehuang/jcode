use super::*;

#[cfg(feature = "aws-sdk")]
#[test]
fn inference_profile_discovery_reads_all_sdk_pages() {
    use std::io::{BufRead, Write};
    let _guard = lock_test_env();
    let _region = EnvVarGuard::set(REGION_ENV, "eu-west-2");
    let _model = EnvVarGuard::remove("JCODE_BEDROCK_MODEL");
    let home = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", home.path().to_str().unwrap());
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        for index in 0..8 {
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            std::time::Instant::now() < deadline,
                            "SDK catalog request timed out"
                        );
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(err) => panic!("accept: {err}"),
                }
            };
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                .unwrap();
            let mut reader = std::io::BufReader::new(&stream);
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
            }
            if matches!(index, 5 | 7) {
                assert!(request.contains("/inference-profiles"));
                let body = r#"{"message":"access denied"}"#;
                write!(stream, "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                continue;
            }
            let page = index % 3;
            let body = if page == 0 {
                assert!(request.contains("/foundation-models"));
                json!({"modelSummaries": []})
            } else {
                assert!(request.contains("/inference-profiles"));
                if page == 2 { assert!(request.contains("nextToken=second-page")); }
                let profile = |id: &str, status: &str| json!({
                    "inferenceProfileName": id,
                    "inferenceProfileId": id,
                    "inferenceProfileArn": format!("arn:aws:bedrock:us-east-1:123456789012:inference-profile/{id}"),
                    "type": "SYSTEM_DEFINED", "status": status, "models": []
                });
                let mut body = json!({"inferenceProfileSummaries": [
                    profile(&format!("profile-{index}"), "ACTIVE"),
                    if page == 1 { profile("us.anthropic.claude-opus-6-v1", "INACTIVE") }
                    else { profile("us.anthropic.claude-opus-5-6", "ACTIVE") }
                ]});
                if page == 1 { body["nextToken"] = json!("second-page"); }
                body
            }.to_string();
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let config = aws_sdk_bedrock::config::Builder::new()
            .behavior_version(aws_config::BehaviorVersion::latest())
            .region(aws_types::region::Region::new("us-east-1"))
            .credentials_provider(aws_credential_types::Credentials::new(
                "test", "test", None, None, "test",
            ))
            .endpoint_url(endpoint)
            .build();
        let client = BedrockControlClient::from_conf(config);
        let provider = BedrockProvider::new();
        let (_, profiles) = provider.refresh_catalog_with_client(&client).await.unwrap();
        assert!(profiles.contains(&"profile-1".into()));
        assert!(profiles.contains(&"profile-2".into()));
        assert!(profiles.iter().all(|id| !id.contains("opus-6-v1")));
        assert!(
            !BedrockProvider::new().has_catalog(),
            "SDK region differs from env"
        );
        let _region = EnvVarGuard::set(REGION_ENV, "us-east-1");
        let cached = BedrockProvider::new();
        assert!(cached.has_catalog());
        assert!(cached.replace_placeholder_default_model("us.anthropic.claude-opus-5-6"));
        for page in [2, 1] {
            assert!(provider.refresh_catalog_with_client(&client).await.is_err());
            for snapshot in [&provider, &BedrockProvider::new()] {
                assert_eq!(
                    *snapshot.fetched_inference_profiles.read().unwrap(),
                    profiles,
                    "failed profile page {page} replaced the good catalog"
                );
            }
        }
    });
    server.join().unwrap();
}

#[test]
fn opus_low_effort_default_and_explicit_overrides() {
    let _guard = lock_test_env();
    let _model = EnvVarGuard::remove("JCODE_BEDROCK_MODEL");
    let _effort = EnvVarGuard::remove("JCODE_BEDROCK_EFFORT");
    let p = BedrockProvider::new();
    assert_eq!(p.reasoning_effort().as_deref(), Some("low"));
    #[cfg(feature = "aws-sdk")]
    assert_eq!(
        p.additional_request_fields().unwrap(),
        Some(BedrockProvider::json_to_document(
            &json!({"output_config": {"effort": "low"}})
        ))
    );
    p.set_reasoning_effort("max").unwrap();
    assert_eq!(p.fork().reasoning_effort().as_deref(), Some("max"));
    #[cfg(feature = "aws-sdk")]
    assert_eq!(
        p.additional_request_fields().unwrap(),
        Some(BedrockProvider::json_to_document(
            &json!({"output_config": {"effort": "max"}})
        ))
    );
    assert!(p.set_reasoning_effort("disabled").is_err());
    assert_eq!(p.reasoning_effort().as_deref(), Some("max"));
    p.set_reasoning_effort("default").unwrap();
    assert_eq!(p.reasoning_effort().as_deref(), Some("low"));
    p.set_model("anthropic.claude-3-5-sonnet-20241022-v2:0")
        .unwrap();
    assert_eq!(p.reasoning_effort(), None);
    #[cfg(feature = "aws-sdk")]
    assert_eq!(p.additional_request_fields().unwrap(), None);
    let _effort = EnvVarGuard::set("JCODE_BEDROCK_EFFORT", "high");
    assert_eq!(
        BedrockProvider::new().reasoning_effort().as_deref(),
        Some("high")
    );
    #[cfg(feature = "aws-sdk")]
    {
        let _effort = EnvVarGuard::set("JCODE_BEDROCK_EFFORT", "invalid");
        assert!(BedrockProvider::new().additional_request_fields().is_err());
    }
}

#[test]
fn opus_default_routes_stay_in_geography() {
    for (regions, prefix) in [
        (
            vec!["us-east-1", "us-east-2", "us-west-1", "us-west-2"],
            "us",
        ),
        (
            vec![
                "eu-central-1",
                "eu-central-2",
                "eu-north-1",
                "eu-south-1",
                "eu-south-2",
                "eu-west-1",
                "eu-west-3",
            ],
            "eu",
        ),
        (vec!["ap-southeast-2", "ap-southeast-4"], "au"),
        (vec!["ap-northeast-1", "ap-northeast-3"], "jp"),
    ] {
        for region in regions {
            assert_eq!(
                BedrockProvider::opus_default_route(DEFAULT_MODEL, Some(region)).unwrap(),
                format!("{prefix}.{DEFAULT_MODEL}")
            );
            let newer = BedrockProvider::opus_default_route(OPUS_5_6, Some(region));
            if prefix == "us" {
                assert_eq!(newer.unwrap(), format!("us.{OPUS_5_6}"));
            } else {
                assert!(newer.is_err());
            }
        }
    }
    assert_eq!(
        BedrockProvider::opus_default_route(DEFAULT_MODEL, Some("eu-west-2")).unwrap(),
        DEFAULT_MODEL
    );
    for region in [
        None,
        Some("ap-southeast-1"),
        Some("ap-northeast-2"),
        Some("ca-central-1"),
        Some("ca-west-1"),
        Some("us-gov-west-1"),
        Some("cn-north-1"),
        Some("sa-east-1"),
        Some("unknown"),
    ] {
        let error = BedrockProvider::opus_default_route(DEFAULT_MODEL, region).unwrap_err();
        assert!(error.to_string().contains("explicit inference profile"));
        assert!(!BedrockProvider::is_default_model_eligible(
            OPUS_5_6, region
        ));
        assert!(!BedrockProvider::is_default_model_eligible(
            &format!("us.{OPUS_5_6}"),
            region
        ));
    }
}

#[test]
fn scoped_catalog_promotion_requires_a_listed_profile_and_stops_at_first_use() {
    let _guard = lock_test_env();
    let _model = EnvVarGuard::remove("JCODE_BEDROCK_MODEL");
    let _effort = EnvVarGuard::remove("JCODE_BEDROCK_EFFORT");
    let _region = EnvVarGuard::set(REGION_ENV, "us-east-1");
    let p = BedrockProvider::new().with_usage_recorder(|_, _| Box::pin(async { None }));
    let regional = format!("us.{OPUS_5_6}");
    assert_eq!(p.model(), OPUS_5_5);
    assert!(!p.replace_placeholder_default_model(&regional));
    *p.fetched_models.write().unwrap() = vec![OPUS_5_5.into(), OPUS_5_6.into()];
    *p.fetched_inference_profiles.write().unwrap() =
        vec![format!("us.{OPUS_5_5}"), format!("global.{OPUS_5_6}")];
    assert!(!p.replace_placeholder_default_model(OPUS_5_6));
    assert!(!p.replace_placeholder_default_model(&regional));
    assert!(
        !p.model_routes()
            .iter()
            .any(|r| r.available && r.model == OPUS_5_6)
    );
    p.fetched_inference_profiles
        .write()
        .unwrap()
        .push(regional.clone());
    assert!(p.replace_placeholder_default_model(&regional));
    assert_eq!(p.model(), regional);
    assert_eq!(p.reasoning_effort().as_deref(), Some("low"));
    assert_eq!(p.context_window(), 1_000_000);
    assert!(p.supports_image_input());
    assert!(BedrockProvider::model_supports_tools(&regional));
    let fork = p.fork_provider();
    assert!(fork.usage_recorder.is_some());
    assert!(fork.model_for_request(Some("eu-central-1")).is_err());
    assert!(fork.replace_placeholder_default_model(OPUS_5_5));
    assert_eq!(p.model_for_request(Some("us-east-1")).unwrap(), regional);
    assert!(!p.replace_placeholder_default_model(OPUS_5_5));
    assert!(
        !p.fork_provider()
            .replace_placeholder_default_model(OPUS_5_5)
    );
    assert_eq!(p.model(), regional);
}

#[test]
fn global_and_foreign_profiles_require_explicit_opt_in() {
    let _guard = lock_test_env();
    let _model = EnvVarGuard::remove("JCODE_BEDROCK_MODEL");
    let global = format!("global.{OPUS_5_6}");
    let foreign = format!("us.{OPUS_5_6}");
    let arn = format!("arn:aws:bedrock:us-east-1:123456789012:inference-profile/{foreign}");
    for (region, prefix) in [
        ("eu-central-1", "eu."),
        ("eu-west-2", ""),
        ("ap-southeast-2", "au."),
        ("ap-northeast-1", "jp."),
    ] {
        let _region = EnvVarGuard::set(REGION_ENV, region);
        let local = format!("{prefix}{OPUS_5_5}");
        let mut profiles = vec![global.clone(), foreign.clone(), arn.clone()];
        let mut required = HashSet::from([OPUS_5_6.to_owned()]);
        if !prefix.is_empty() {
            profiles.push(local.clone());
            required.insert(OPUS_5_5.to_owned());
        }
        BedrockProvider::persist_catalog(
            Some(region.into()),
            &[OPUS_5_5.into(), OPUS_5_6.into()],
            &profiles,
            &required,
            &HashMap::new(),
            &HashSet::new(),
        );
        let p = BedrockProvider::new();
        let routes = p.model_routes();
        assert!(routes.iter().any(|r| r.model == local && r.available));
        assert!(routes.iter().any(|r| r.model == global && r.available));
        for route in routes.iter().filter(|r| {
            r.available && BedrockProvider::is_default_model_eligible(&r.model, Some(region))
        }) {
            assert_eq!(BedrockProvider::normalize_model_id(&route.model), OPUS_5_5);
        }
        assert_eq!(p.model_for_request(Some(region)).unwrap(), local);
        p.set_model(OPUS_5_6).unwrap();
        assert_eq!(p.model(), OPUS_5_6);
        assert!(p.model_for_request(Some(region)).is_err());
        for id in [&global, &foreign, &arn] {
            assert!(!BedrockProvider::is_default_model_eligible(
                id,
                Some(region)
            ));
            p.set_model(id).unwrap();
            assert_eq!(&p.model_for_request(Some(region)).unwrap(), id);
        }
    }
}

#[test]
fn explicit_placeholder_pins_survive_refresh_but_automatic_choices_can_advance() {
    let _guard = lock_test_env();
    let _region = EnvVarGuard::set(REGION_ENV, "us-west-1");
    let _model = EnvVarGuard::remove("JCODE_BEDROCK_MODEL");
    let future = "anthropic.claude-opus-6-v1:0";
    let newer = format!("us.{OPUS_5_6}");
    BedrockProvider::persist_catalog(
        BedrockProvider::configured_region(),
        &[future.into()],
        &[newer.clone(), format!("global.{future}")],
        &HashSet::new(),
        &HashMap::new(),
        &HashSet::new(),
    );
    let p = BedrockProvider::new();
    assert!(p.replace_placeholder_default_model(&newer));
    assert!(p.replace_placeholder_default_model(future));
    assert_eq!(p.model_for_request(Some("us-west-1")).unwrap(), future);
    let env_pin = {
        let _pin = EnvVarGuard::set("JCODE_BEDROCK_MODEL", OPUS_5_5);
        BedrockProvider::new()
    };
    let session_pin = BedrockProvider::new();
    session_pin.set_model(OPUS_5_5).unwrap();
    for pinned in [env_pin, session_pin] {
        assert!(!pinned.replace_placeholder_default_model(&newer));
        assert!(
            !pinned
                .fork_provider()
                .replace_placeholder_default_model(&newer)
        );
        assert_eq!(pinned.model(), OPUS_5_5);
    }
}

#[test]
fn opus_explicit_routes_and_metadata() {
    for prefix in ["us.", "eu.", "au.", "jp.", "global."] {
        let model = format!("{prefix}{DEFAULT_MODEL}");
        assert_eq!(
            BedrockProvider::opus_default_route(&model, Some("ap-south-1")).unwrap(),
            model
        );
        assert!(BedrockProvider::is_bedrock_model_id(&model));
        assert_eq!(
            BedrockProvider::foundation_model_id_from_profile_id(&model).as_deref(),
            Some(DEFAULT_MODEL)
        );
        let info = BedrockProvider::model_info(&model);
        assert_eq!(info.context_tokens, 1_000_000);
        assert_eq!(info.max_output_tokens, 128_000);
        assert!(info.supports_tools && info.supports_vision && info.supports_reasoning);
        assert!(info.pricing.is_none());
    }
    let arn = "arn:aws:bedrock:us-east-1:123456789012:application-inference-profile/custom";
    assert_eq!(BedrockProvider::opus_default_route(arn, None).unwrap(), arn);
}

#[test]
fn opus_default_ignores_cached_global_routes_and_preserves_explicit_choice() {
    let _guard = lock_test_env();
    let _model = EnvVarGuard::remove("JCODE_BEDROCK_MODEL");
    let p = BedrockProvider::new();
    assert_eq!(p.model(), DEFAULT_MODEL);
    let global = format!("global.{DEFAULT_MODEL}");
    p.inference_profile_routes
        .write()
        .unwrap()
        .insert(DEFAULT_MODEL.to_string(), global.clone());
    *p.fetched_inference_profiles.write().unwrap() = vec![global.clone()];
    assert!(!p.replace_placeholder_default_model(&global));
    p.set_model(DEFAULT_MODEL).unwrap();
    assert_eq!(p.model(), DEFAULT_MODEL);
    assert!(p.all_display_models().contains(&DEFAULT_MODEL.to_string()));
    p.set_model(&global).unwrap();
    assert_eq!(p.model(), global);
    let _model = EnvVarGuard::set("JCODE_BEDROCK_MODEL", &global);
    assert_eq!(BedrockProvider::new().model(), global);
}

#[cfg(feature = "aws-sdk")]
#[test]
fn opus_request_omits_sampling_overrides_but_preserves_limits() {
    let _guard = lock_test_env();
    let _temperature = EnvVarGuard::set("JCODE_BEDROCK_TEMPERATURE", "0.2");
    let _top_p = EnvVarGuard::set("JCODE_BEDROCK_TOP_P", "0.8");
    let _tokens = EnvVarGuard::set("JCODE_BEDROCK_MAX_TOKENS", "8192");
    let _stops = EnvVarGuard::set("JCODE_BEDROCK_STOP_SEQUENCES", "END, STOP");
    for id in [OPUS_5_5, OPUS_5_6] {
        for prefix in [
            "",
            "us.",
            "eu.",
            "au.",
            "jp.",
            "global.",
            "arn:aws:bedrock:us-east-1:123456789012:inference-profile/us.",
        ] {
            let config = BedrockProvider::inference_config(&format!("{prefix}{id}")).unwrap();
            assert_eq!(config.temperature(), None);
            assert_eq!(config.top_p(), None);
            assert_eq!(config.max_tokens(), Some(8192));
            assert_eq!(config.stop_sequences(), &["END", "STOP"]);
        }
    }
    let old =
        BedrockProvider::inference_config("anthropic.claude-3-5-sonnet-20241022-v2:0").unwrap();
    assert_eq!(old.temperature(), Some(0.2));
    assert_eq!(old.top_p(), Some(0.8));
    let _tokens = EnvVarGuard::remove("JCODE_BEDROCK_MAX_TOKENS");
    let _stops = EnvVarGuard::remove("JCODE_BEDROCK_STOP_SEQUENCES");
    assert!(BedrockProvider::inference_config(DEFAULT_MODEL).is_none());
}

#[cfg(feature = "aws-sdk")]
#[tokio::test]
async fn bedrock_terminal_usage_precedes_end_even_without_a_listener() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static RECORDED: AtomicUsize = AtomicUsize::new(0);
    let record: UsageRecorder = |model, report| {
        Box::pin(async move {
            assert_eq!(model, "profile.actual");
            assert_eq!(report.input_tokens, Some(10));
            assert_eq!(report.cache_read_input_tokens, Some(80));
            RECORDED.fetch_add(1, Ordering::SeqCst);
            Some(StreamEvent::MeteredCost(Some(1000)))
        })
    };
    let usage = || {
        Some(StreamEvent::TokenUsage {
            input_tokens: Some(10),
            output_tokens: Some(2),
            cache_read_input_tokens: Some(80),
            cache_creation_input_tokens: Some(7),
        })
    };
    let (tx, mut rx) = mpsc::channel(3);
    finish_response(
        &tx,
        Some(record),
        "profile.actual".into(),
        usage(),
        Some("stop".into()),
    )
    .await;
    assert_eq!(RECORDED.load(Ordering::SeqCst), 1);
    assert!(matches!(
        rx.try_recv().unwrap(),
        Ok(StreamEvent::MeteredCost(Some(1000)))
    ));
    assert!(matches!(
        rx.try_recv().unwrap(),
        Ok(StreamEvent::TokenUsage { .. })
    ));
    assert!(matches!(
        rx.try_recv().unwrap(),
        Ok(StreamEvent::MessageEnd { .. })
    ));
    drop(rx);
    finish_response(&tx, Some(record), "profile.actual".into(), usage(), None).await;
    finish_response(&tx, Some(record), "rejected".into(), None, None).await;
    assert_eq!(RECORDED.load(Ordering::SeqCst), 2);
}

#[cfg(feature = "aws-sdk")]
#[test]
fn bedrock_metadata_preserves_disjoint_cache_usage() {
    for (read, write) in [
        (Some(400), Some(200)),
        (Some(0), Some(0)),
        (None, None),
        (Some(-1), Some(-2)),
    ] {
        let usage = aws_sdk_bedrockruntime::types::TokenUsage::builder()
            .input_tokens(100)
            .output_tokens(20)
            .total_tokens(120)
            .set_cache_read_input_tokens(read)
            .set_cache_write_input_tokens(write)
            .build()
            .unwrap();
        let StreamEvent::TokenUsage {
            input_tokens,
            output_tokens,
            cache_read_input_tokens,
            cache_creation_input_tokens,
        } = bedrock_token_usage(&usage)
        else {
            panic!("expected token usage");
        };
        assert_eq!(input_tokens, Some(100));
        assert_eq!(output_tokens, Some(20));
        assert_eq!(
            cache_read_input_tokens,
            read.and_then(|v| u64::try_from(v).ok())
        );
        assert_eq!(
            cache_creation_input_tokens,
            write.and_then(|v| u64::try_from(v).ok())
        );
    }
}
use std::ffi::{OsStr, OsString};
use std::sync::{Mutex, MutexGuard, OnceLock};

#[cfg(feature = "aws-sdk")]
#[test]
fn bedrock_tool_schema_removes_top_level_combinators() {
    let schema = json!({
        "oneOf": [
            {"type": "object", "properties": {"action": {"const": "list"}}},
            {"type": "object", "properties": {"query": {"type": "string"}}}
        ],
        "allOf": [
            {"type": "object", "properties": {"category": {"type": "string"}}, "required": ["category"]}
        ]
    });

    let normalized = BedrockProvider::bedrock_input_schema(&schema);
    for keyword in ["oneOf", "anyOf", "allOf"] {
        assert!(normalized.get(keyword).is_none(), "removed {keyword}");
    }
    assert_eq!(normalized["type"], "object");
    assert!(normalized["properties"]["action"].is_object());
    assert!(normalized["properties"]["query"].is_object());
    assert!(normalized["properties"]["category"].is_object());
    assert_eq!(normalized["required"], json!(["category"]));
}

// Drop the environment override before the temporary directory, and unlock last.
struct TestEnvGuard {
    _home: EnvVarGuard,
    root: tempfile::TempDir,
    _lock: MutexGuard<'static, ()>,
}

fn lock_test_env() -> TestEnvGuard {
    static ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let lock = ENV_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let root = tempfile::tempdir().unwrap();
    let home = EnvVarGuard::set("JCODE_HOME", root.path().as_os_str());
    TestEnvGuard {
        _home: home,
        root,
        _lock: lock,
    }
}

struct EnvVarGuard {
    key: &'static str,
    previous: Option<OsString>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: impl AsRef<OsStr>) -> Self {
        let previous = jcode_env::var_os(key);
        jcode_core::env::set_var(key, value);
        Self { key, previous }
    }

    fn remove(key: &'static str) -> Self {
        let previous = jcode_env::var_os(key);
        jcode_core::env::remove_var(key);
        Self { key, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        if let Some(value) = self.previous.as_ref() {
            jcode_core::env::set_var(self.key, value);
        } else {
            jcode_core::env::remove_var(self.key);
        }
    }
}

#[test]
fn bedrock_env_file_is_isolated_under_jcode_home() {
    let guard = lock_test_env();
    let xdg = tempfile::tempdir().unwrap();
    let _xdg = EnvVarGuard::set("XDG_CONFIG_HOME", xdg.path().as_os_str());
    let _token = EnvVarGuard::remove(API_KEY_ENV);
    let config = guard.root.path().join("config/jcode");
    assert_eq!(jcode_storage::app_config_dir().unwrap(), config);
    assert_eq!(BedrockProvider::configured_bearer_token(), None);

    jcode_provider_env::save_env_value_to_env_file(API_KEY_ENV, ENV_FILE, Some("isolated-token"))
        .unwrap();
    jcode_core::env::remove_var(API_KEY_ENV);
    assert!(
        std::fs::read_to_string(config.join(ENV_FILE))
            .unwrap()
            .contains("isolated-token")
    );
    assert_eq!(
        BedrockProvider::configured_bearer_token().as_deref(),
        Some("isolated-token")
    );
    assert!(std::fs::read_dir(xdg.path()).unwrap().next().is_none());

    // Switching to another sandbox must not read the previous test's fixture.
    let next = tempfile::tempdir().unwrap();
    let _home = EnvVarGuard::set("JCODE_HOME", next.path().as_os_str());
    assert_eq!(BedrockProvider::configured_bearer_token(), None);
}

#[test]
fn detects_env_credentials_requires_region_and_credential_hint() {
    let _guard = lock_test_env();
    let _removed = [
        "JCODE_BEDROCK_ENABLE",
        API_KEY_ENV,
        REGION_ENV,
        "AWS_REGION",
        "AWS_DEFAULT_REGION",
        "AWS_PROFILE",
        "JCODE_BEDROCK_PROFILE",
        "AWS_ACCESS_KEY_ID",
        "AWS_SECRET_ACCESS_KEY",
        "AWS_SHARED_CREDENTIALS_FILE",
        "AWS_CONFIG_FILE",
    ]
    .map(EnvVarGuard::remove);
    jcode_core::env::set_var(REGION_ENV, "us-east-1");
    assert!(!BedrockProvider::has_credentials());
    jcode_core::env::set_var("AWS_PROFILE", "test");
    assert!(BedrockProvider::has_credentials());
}

#[test]
fn explicit_enable_marks_configured_for_instance_metadata_credentials() {
    let _guard = lock_test_env();
    let _enabled = EnvVarGuard::set("JCODE_BEDROCK_ENABLE", "1");
    assert!(BedrockProvider::has_credentials());
}

#[test]
fn detects_bedrock_login_env_file_credentials() {
    let _guard = lock_test_env();
    let _removed = [
        "JCODE_BEDROCK_ENABLE",
        API_KEY_ENV,
        REGION_ENV,
        "AWS_REGION",
        "AWS_DEFAULT_REGION",
        "AWS_PROFILE",
        "JCODE_BEDROCK_PROFILE",
        "AWS_ACCESS_KEY_ID",
    ]
    .map(EnvVarGuard::remove);

    assert!(!BedrockProvider::has_credentials());
    jcode_provider_env::save_env_value_to_env_file(API_KEY_ENV, ENV_FILE, Some("test-key"))
        .unwrap();
    jcode_core::env::remove_var(API_KEY_ENV);
    assert!(!BedrockProvider::has_credentials());

    jcode_provider_env::save_env_value_to_env_file(REGION_ENV, ENV_FILE, Some("us-east-2"))
        .unwrap();
    jcode_core::env::remove_var(REGION_ENV);

    assert_eq!(
        BedrockProvider::configured_bearer_token().as_deref(),
        Some("test-key")
    );
    assert_eq!(
        BedrockProvider::configured_region().as_deref(),
        Some("us-east-2")
    );
    assert!(BedrockProvider::has_credentials());
}

#[test]
fn configured_profile_from_bedrock_env_overrides_stale_bearer_token() {
    let _guard = lock_test_env();
    let _removed = [
        "JCODE_BEDROCK_ENABLE",
        API_KEY_ENV,
        REGION_ENV,
        "AWS_REGION",
        "AWS_DEFAULT_REGION",
        "AWS_PROFILE",
        "JCODE_BEDROCK_PROFILE",
        "AWS_ACCESS_KEY_ID",
        "AWS_SECRET_ACCESS_KEY",
        "AWS_SHARED_CREDENTIALS_FILE",
        "AWS_CONFIG_FILE",
    ]
    .map(EnvVarGuard::remove);

    jcode_provider_env::save_env_value_to_env_file(
        API_KEY_ENV,
        ENV_FILE,
        Some("expired-bearer-token"),
    )
    .unwrap();
    jcode_provider_env::save_env_value_to_env_file(REGION_ENV, ENV_FILE, Some("us-east-2"))
        .unwrap();
    jcode_provider_env::save_env_value_to_env_file(
        "JCODE_BEDROCK_PROFILE",
        ENV_FILE,
        Some("jcode-operator"),
    )
    .unwrap();

    assert_eq!(
        BedrockProvider::configured_profile().as_deref(),
        Some("jcode-operator")
    );
    assert_eq!(
        BedrockProvider::configured_bearer_token().as_deref(),
        Some("expired-bearer-token")
    );
    assert_eq!(BedrockProvider::configured_bearer_token_for_runtime(), None);
    assert!(BedrockProvider::has_credentials());
}

#[test]
fn switches_arbitrary_model_ids() {
    let _guard = lock_test_env();
    let p = BedrockProvider::new();
    p.set_model("us.anthropic.claude-3-5-sonnet-20241022-v2:0")
        .unwrap();
    assert_eq!(p.model(), "us.anthropic.claude-3-5-sonnet-20241022-v2:0");
}

#[test]
fn maps_profile_required_foundation_model_to_inference_profile() {
    let _guard = lock_test_env();
    let _region = EnvVarGuard::set(REGION_ENV, "us-east-1");
    let p = BedrockProvider::new();
    p.profile_required_models
        .write()
        .unwrap()
        .insert("amazon.nova-2-lite-v1:0".to_string());
    p.inference_profile_routes.write().unwrap().insert(
        "amazon.nova-2-lite-v1:0".to_string(),
        "us.amazon.nova-2-lite-v1:0".to_string(),
    );

    p.set_model("amazon.nova-2-lite-v1:0").unwrap();

    assert_eq!(p.model(), "us.amazon.nova-2-lite-v1:0");
}

#[test]
fn maps_foundation_model_from_stale_cached_profile_list() {
    let _guard = lock_test_env();
    let _region = EnvVarGuard::set(REGION_ENV, "us-east-1");
    let p = BedrockProvider::new();
    *p.fetched_inference_profiles.write().unwrap() = vec![
        "global.amazon.nova-2-lite-v1:0".to_string(),
        "us.amazon.nova-2-lite-v1:0".to_string(),
    ];

    p.set_model("amazon.nova-2-lite-v1:0").unwrap();

    assert_eq!(p.model(), "us.amazon.nova-2-lite-v1:0");
}

#[test]
fn hides_profile_required_foundation_model_when_profile_route_exists() {
    let _guard = lock_test_env();
    let p = BedrockProvider::new();
    *p.fetched_models.write().unwrap() = vec!["amazon.nova-2-lite-v1:0".to_string()];
    *p.fetched_inference_profiles.write().unwrap() = vec!["us.amazon.nova-2-lite-v1:0".to_string()];
    p.profile_required_models
        .write()
        .unwrap()
        .insert("amazon.nova-2-lite-v1:0".to_string());
    p.inference_profile_routes.write().unwrap().insert(
        "amazon.nova-2-lite-v1:0".to_string(),
        "us.amazon.nova-2-lite-v1:0".to_string(),
    );

    let display = p.all_display_models();

    assert!(
        !display
            .iter()
            .any(|model| model == "amazon.nova-2-lite-v1:0")
    );
    assert!(
        display
            .iter()
            .any(|model| model == "us.amazon.nova-2-lite-v1:0")
    );
}

#[test]
fn hides_foundation_model_when_profile_route_exists() {
    let _guard = lock_test_env();
    let _region = EnvVarGuard::set(REGION_ENV, "us-east-1");
    let p = BedrockProvider::new();
    *p.fetched_models.write().unwrap() = vec!["amazon.nova-2-lite-v1:0".to_string()];
    *p.fetched_inference_profiles.write().unwrap() = vec!["us.amazon.nova-2-lite-v1:0".to_string()];
    p.inference_profile_routes.write().unwrap().insert(
        "amazon.nova-2-lite-v1:0".to_string(),
        "us.amazon.nova-2-lite-v1:0".to_string(),
    );

    let display = p.all_display_models();

    assert!(
        !display
            .iter()
            .any(|model| model == "amazon.nova-2-lite-v1:0")
    );
    assert!(
        display
            .iter()
            .any(|model| model == "us.amazon.nova-2-lite-v1:0")
    );
}

#[test]
fn profile_required_foundation_model_without_profile_route_is_disabled() {
    let _guard = lock_test_env();
    let p = BedrockProvider::new();
    *p.fetched_models.write().unwrap() = vec!["amazon.nova-2-lite-v1:0".to_string()];
    p.profile_required_models
        .write()
        .unwrap()
        .insert("amazon.nova-2-lite-v1:0".to_string());

    let route = p
        .model_routes()
        .into_iter()
        .find(|route| route.model == "amazon.nova-2-lite-v1:0")
        .expect("profile-required foundation model should be listed with a reason");

    assert!(!route.available);
    assert!(route.detail.contains("requires an inference profile"));
}

#[test]
fn global_inference_profiles_use_foundation_capabilities_and_detail() {
    let _guard = lock_test_env();
    let p = BedrockProvider::new();
    *p.fetched_inference_profiles.write().unwrap() =
        vec!["global.amazon.nova-2-lite-v1:0".to_string()];

    let route = p
        .model_routes()
        .into_iter()
        .find(|route| route.model == "global.amazon.nova-2-lite-v1:0")
        .expect("global inference profile should be listed");

    assert!(route.available);
    assert!(
        route
            .detail
            .contains("inference profile for amazon.nova-2-lite-v1:0")
    );
    assert!(route.detail.contains("tools"));
    assert!(!route.detail.contains("no tools"));
}

#[test]
fn ignores_persisted_bedrock_catalog_from_different_region() {
    let _guard = lock_test_env();
    {
        let _region = EnvVarGuard::set(REGION_ENV, "us-east-1");
        BedrockProvider::persist_catalog(
            BedrockProvider::configured_region(),
            &["openai.gpt-oss-120b-1:0".to_string()],
            &[],
            &HashSet::new(),
            &HashMap::new(),
            &HashSet::new(),
        );
    }
    let _region = EnvVarGuard::set(REGION_ENV, "us-east-2");

    let p = BedrockProvider::new();

    assert!(p.fetched_models.read().unwrap().is_empty());
}

#[test]
fn prefers_region_inference_profile_over_global_profile() {
    let _guard = lock_test_env();
    let _region = EnvVarGuard::set(REGION_ENV, "us-east-2");
    let mut routes = HashMap::new();

    BedrockProvider::insert_preferred_profile_route(
        &mut routes,
        "amazon.nova-2-lite-v1:0",
        "global.amazon.nova-2-lite-v1:0",
    );
    BedrockProvider::insert_preferred_profile_route(
        &mut routes,
        "amazon.nova-2-lite-v1:0",
        "us.amazon.nova-2-lite-v1:0",
    );

    assert_eq!(
        routes.get("amazon.nova-2-lite-v1:0").map(String::as_str),
        Some("us.amazon.nova-2-lite-v1:0")
    );
}

#[test]
fn known_context_and_vision_capabilities() {
    let _guard = lock_test_env();
    let p = BedrockProvider::new();
    p.set_model("anthropic.claude-3-5-sonnet-20241022-v2:0")
        .unwrap();
    assert!(p.supports_image_input());
    assert_eq!(p.context_window(), 200_000);
    p.set_model("amazon.nova-micro-v1:0").unwrap();
    assert!(!p.supports_image_input());
    assert_eq!(p.context_window(), 128_000);
}

#[test]
fn known_no_tool_models_do_not_advertise_tools() {
    assert!(!BedrockProvider::model_info("us.deepseek.r1-v1:0").supports_tools);
    assert!(!BedrockProvider::model_info("deepseek.v3.2").supports_tools);
    assert!(!BedrockProvider::model_info("mistral.mistral-large-3-675b-instruct").supports_tools);
    assert!(!BedrockProvider::model_info("openai.gpt-oss-120b-1:0").supports_tools);
    assert!(BedrockProvider::model_info("us.amazon.nova-2-lite-v1:0").supports_tools);
    assert!(BedrockProvider::model_info("us.anthropic.claude-sonnet-4-6").supports_tools);
    assert!(BedrockProvider::model_info("zai.glm-5").supports_tools);
    assert!(BedrockProvider::model_info("global.zai.glm-5.3").supports_tools);
}

#[test]
fn error_classification_mentions_model_access() {
    let message = BedrockProvider::classify_error_message(
        "ValidationException: The provided model identifier is invalid",
    );
    assert!(message.contains("model"));
    assert!(message.contains("region"));
}

#[test]
fn error_classification_mentions_legacy_models() {
    let message = BedrockProvider::classify_error_message(
        "Access denied. This Model is marked by provider as Legacy and you have not been actively using the model in the last 30 days",
    );
    assert!(message.contains("legacy"));
    assert!(message.contains("active"));
    assert!(!message.starts_with("AWS IAM denied"));
}

#[test]
fn tool_use_streaming_error_is_not_classified_as_legacy_sdk_type_name() {
    let message = BedrockProvider::classify_error_message(
        "ValidationException: This model doesn't support tool use in streaming mode. extensions_1x: {hyper_util::client::legacy::connect::http::HttpInfo}",
    );
    assert!(message.contains("does not support tool use"));
    assert!(!message.starts_with("This Bedrock model is marked as legacy"));
}

#[test]
fn expired_sso_error_is_concise_and_actionable() {
    let message = BedrockProvider::classify_error_message(
        "ServiceError(ServiceError { source: AccessDeniedException(AccessDeniedException { message: Some(\"Bearer Token has expired\") }) })",
    );
    assert_eq!(
        message,
        "AWS SSO/session credentials look expired. Run `aws sso login --profile <profile>` and retry."
    );
}

#[test]
fn bedrock_worker_missing_profile_does_not_dump_the_sdk_source_chain() {
    let raw = "DispatchFailure(DispatchFailure { source: ConnectorError { kind: Other(None), source: CredentialsNotLoaded(CredentialsNotLoaded { source: None }), connection: Unknown } })";
    let message = BedrockProvider::classify_error_message(raw);
    assert!(message.contains("/login bedrock"), "{message}");
    assert!(!message.contains("DispatchFailure"));
    assert!(!jcode_provider_core::classify_failover_error_message(&message).should_failover());
    let quoted = format!("ServiceError: AccessDeniedException: quoted {raw}");
    assert!(BedrockProvider::classify_error_message(&quoted).starts_with("AWS IAM denied"));
    let stop = jcode_provider_core::recovery::HOSTED_UNKNOWN;
    assert_eq!(
        BedrockProvider::classify_error_message(&format!("{raw} {stop}")),
        stop
    );
}

#[test]
fn missing_credentials_error_omits_sdk_blob() {
    let message = BedrockProvider::classify_error_message(
        "CredentialsNotLoaded: could not load credentials from any provider; extensions_1x: noisy sdk internals",
    );
    assert!(message.contains("AWS credentials were not found"));
    assert!(!message.contains("extensions_1x"));
}

#[test]
fn legacy_model_route_is_unavailable_with_reason() {
    let _guard = lock_test_env();
    let p = BedrockProvider::new();
    *p.fetched_models.write().unwrap() = vec!["anthropic.claude-3-haiku-20240307-v1:0".to_string()];
    p.legacy_models
        .write()
        .unwrap()
        .insert("anthropic.claude-3-haiku-20240307-v1:0".to_string());

    let route = p
        .model_routes()
        .into_iter()
        .find(|route| route.model == "anthropic.claude-3-haiku-20240307-v1:0")
        .expect("legacy route should be listed");

    assert!(!route.available);
    assert!(route.detail.contains("legacy"));
}

#[tokio::test]
#[ignore = "requires AWS credentials and enabled Bedrock model access"]
async fn bedrock_live_smoke_test() {
    if jcode_env::var("JCODE_BEDROCK_LIVE_TEST").ok().as_deref() != Some("1") {
        return;
    }
    let provider = BedrockProvider::new();
    let output = provider
        .complete_simple("say bedrock ok and nothing else", "")
        .await
        .expect("live Bedrock completion");
    assert!(output.to_ascii_lowercase().contains("bedrock ok"));
}
