use super::OpenRouterProvider;
use futures::StreamExt;
use jcode_base::config::{NamedProviderConfig, NamedProviderModelConfig};
use jcode_message_types::Message;
use jcode_provider_core::Provider;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::Duration;

const MODELS: &[&str] = &[
    "muse-spark-1.3",
    "muse-spark-1.3-contributor",
    "muse-spark-1.2",
    "muse-spark-1.2-contributor",
    "muse-spark-1.1",
];

fn profile(model: &str) -> NamedProviderConfig {
    NamedProviderConfig {
        base_url: "https://api.meta.ai/v1".into(),
        api_key: Some("test".into()),
        default_model: Some(model.into()),
        ..Default::default()
    }
}

#[test]
fn meta_muse_selector_matches_official_levels_for_every_catalog_model() {
    let _lock = super::tests::ENV_LOCK.lock();
    let _namespace = super::tests::EnvVarGuard::remove("JCODE_OPENROUTER_CACHE_NAMESPACE");
    for id in ["meta-muse", "muse"] {
        for &model in MODELS {
            let provider =
                OpenRouterProvider::new_named_openai_compatible(id, &profile(model)).unwrap();
            let mut expected = vec!["minimal", "low", "medium", "high", "xhigh"];
            if model == "muse-spark-1.3" {
                expected.push("max");
            }
            expected.extend(["swarm", "swarm-deep"]);
            assert_eq!(provider.available_efforts(), expected, "{id}/{model}");
            for effort in expected {
                provider.set_reasoning_effort(effort).unwrap();
                assert_eq!(provider.reasoning_effort().as_deref(), Some(effort));
            }
            assert!(provider.set_reasoning_effort("none").is_err());
            assert!(provider.set_reasoning_effort("invalid").is_err());
            if model != "muse-spark-1.3" {
                assert!(provider.set_reasoning_effort("max").is_err());
            }
            provider.set_reasoning_effort("").unwrap();
            assert_eq!(provider.reasoning_effort(), None);
        }
    }
}

#[test]
fn meta_muse_config_and_model_switch_reject_unsupported_efforts() {
    let _lock = super::tests::ENV_LOCK.lock();
    let _namespace = super::tests::EnvVarGuard::remove("JCODE_OPENROUTER_CACHE_NAMESPACE");
    let mut config = profile("muse-spark-1.3");
    config.models = MODELS
        .iter()
        .map(|model| NamedProviderModelConfig {
            id: (*model).into(),
            reasoning_effort: Some("max".into()),
            ..Default::default()
        })
        .collect();
    let provider = OpenRouterProvider::new_named_openai_compatible("meta-muse", &config).unwrap();
    assert_eq!(provider.reasoning_effort().as_deref(), Some("max"));
    for &model in &MODELS[1..] {
        provider.set_model(model).unwrap();
        assert_eq!(provider.reasoning_effort(), None, "{model}");
    }
    provider.set_model("muse-spark-1.3").unwrap();
    assert_eq!(provider.reasoning_effort().as_deref(), Some("max"));
    provider.set_reasoning_effort(" XHIGH ").unwrap();
    assert_eq!(provider.reasoning_effort().as_deref(), Some("xhigh"));
    for &model in MODELS {
        assert_eq!(
            OpenRouterProvider::normalize_meta_muse_effort(model, "none"),
            None
        );
        assert_eq!(
            OpenRouterProvider::normalize_meta_muse_effort(model, "xhigh").as_deref(),
            Some("xhigh")
        );
    }
}

#[test]
fn meta_muse_explicit_support_override_uses_meta_not_deepseek_dialect() {
    let _lock = super::tests::ENV_LOCK.lock();
    let _namespace = super::tests::EnvVarGuard::remove("JCODE_OPENROUTER_CACHE_NAMESPACE");
    for support in [false, true] {
        let mut config = profile("muse-spark-1.2");
        config.supports_reasoning_effort = Some(support);
        let provider =
            OpenRouterProvider::new_named_openai_compatible("meta-muse", &config).unwrap();
        assert!(!provider.supports_deepseek_reasoning_effort());
        assert_eq!(provider.supports_openai_reasoning_effort(), support);
        assert_eq!(provider.available_efforts().is_empty(), !support);
    }
}

fn captured_body(model: &str, effort: &str) -> serde_json::Value {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut request = Vec::new();
        let body = loop {
            let mut buffer = [0; 4096];
            let n = stream.read(&mut buffer).unwrap();
            assert_ne!(n, 0);
            request.extend_from_slice(&buffer[..n]);
            if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
                let length: usize = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap();
                if request.len() >= end + 4 + length {
                    break serde_json::from_slice::<serde_json::Value>(
                        &request[end + 4..end + 4 + length],
                    )
                    .unwrap();
                }
            }
        };
        tx.send(body).unwrap();
        let body = "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n";
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
    });
    let mut config = profile(model);
    config.base_url = format!("http://{address}/v1");
    let provider = OpenRouterProvider::new_named_openai_compatible("meta-muse", &config).unwrap();
    provider.set_reasoning_effort(effort).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let mut stream = provider
            .complete(&[Message::user("hello")], &[], "", None)
            .await
            .unwrap();
        while let Some(event) = stream.next().await {
            event.unwrap();
        }
    });
    let body = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    server.join().unwrap();
    body
}

#[test]
fn meta_muse_wire_efforts_preserve_max_and_use_model_specific_swarm_strength() {
    let _lock = super::tests::ENV_LOCK.lock();
    let _namespace = super::tests::EnvVarGuard::remove("JCODE_OPENROUTER_CACHE_NAMESPACE");
    for &model in MODELS {
        for effort in [
            "minimal",
            "low",
            "medium",
            "high",
            "xhigh",
            "swarm",
            "swarm-deep",
            "",
        ] {
            let body = captured_body(model, effort);
            let expected = match effort {
                "swarm" | "swarm-deep" if model == "muse-spark-1.3" => "max",
                "swarm" | "swarm-deep" => "xhigh",
                other => other,
            };
            if effort.is_empty() {
                assert!(body.get("reasoning_effort").is_none());
            } else {
                assert_eq!(body["reasoning_effort"], expected, "{model}/{effort}");
            }
            assert!(body.get("reasoning").is_none());
        }
    }
    assert_eq!(
        captured_body("muse-spark-1.3", "max")["reasoning_effort"],
        "max"
    );
}

#[test]
fn meta_muse_static_catalog_includes_contributor_variants() {
    let _lock = super::tests::ENV_LOCK.lock();
    let _namespace = super::tests::EnvVarGuard::remove("JCODE_OPENROUTER_CACHE_NAMESPACE");
    let models = jcode_base::provider_catalog::openai_compatible_profile_static_models(
        jcode_provider_metadata::META_MUSE_PROFILE,
    );
    for model in [
        "muse-spark-1.3-contributor",
        "muse-spark-1.2-contributor",
        "muse-spark-1.2",
        "muse-spark-1.1",
    ] {
        assert!(models.iter().any(|id| id == model), "missing {model}");
    }
}
