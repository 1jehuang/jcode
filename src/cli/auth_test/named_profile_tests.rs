use super::*;
use std::io::{Read, Write};

struct SavedEnv(Vec<(&'static str, Option<std::ffi::OsString>)>);

impl SavedEnv {
    fn capture(keys: &[&'static str]) -> Self {
        Self(
            keys.iter()
                .map(|key| (*key, jcode_env::var_os(key)))
                .collect(),
        )
    }
}

impl Drop for SavedEnv {
    fn drop(&mut self) {
        for (key, value) in &self.0 {
            if let Some(value) = value {
                crate::env::set_var(key, value);
            } else {
                crate::env::remove_var(key);
            }
        }
        crate::config::Config::invalidate_cache();
    }
}

fn spawn_recording_catalog() -> (String, std::sync::mpsc::Receiver<String>) {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind catalog");
    listener.set_nonblocking(true).expect("nonblocking catalog");
    let addr = listener.local_addr().expect("catalog address");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < until {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream
                        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                        .ok();
                    let mut bytes = Vec::new();
                    let mut buf = [0u8; 1024];
                    while !bytes.windows(4).any(|part| part == b"\r\n\r\n") {
                        match stream.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => bytes.extend_from_slice(&buf[..n]),
                        }
                    }
                    let _ = tx.send(String::from_utf8_lossy(&bytes).into_owned());
                    let body = r#"{"data":[{"id":"sushi-model"}]}"#;
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(response.as_bytes());
                    return;
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => return,
            }
        }
    });
    (format!("http://{addr}/v1"), rx)
}

#[tokio::test]
async fn auth_test_choice_plan_uses_named_profile_default_model() {
    let _env_guard = crate::storage::lock_test_env();
    let _saved = SavedEnv::capture(&[
        "JCODE_HOME",
        "JCODE_NAMED_PROVIDER_PROFILE",
        "JCODE_PROVIDER_PROFILE_ACTIVE",
        "JCODE_OPENROUTER_API_BASE",
        "JCODE_OPENROUTER_MODEL",
        "JCODE_OPENAI_COMPAT_API_BASE",
        "JCODE_OPENAI_COMPAT_API_KEY_NAME",
        "JCODE_OPENAI_COMPAT_ENV_FILE",
        "JCODE_OPENAI_COMPAT_DEFAULT_MODEL",
        "JCODE_TEST_COMPAT_KEY",
    ]);
    let home = tempfile::tempdir().expect("isolated jcode home");
    crate::env::set_var("JCODE_HOME", home.path());
    let (wrong_base, wrong_requests) = spawn_recording_catalog();
    crate::env::set_var("JCODE_OPENAI_COMPAT_API_BASE", &wrong_base);
    crate::env::set_var("JCODE_OPENAI_COMPAT_API_KEY_NAME", "JCODE_TEST_COMPAT_KEY");
    crate::env::set_var("JCODE_OPENAI_COMPAT_ENV_FILE", "isolated-auth-test.env");
    crate::env::set_var("JCODE_TEST_COMPAT_KEY", "test-only");
    crate::env::remove_var("JCODE_OPENAI_COMPAT_DEFAULT_MODEL");
    crate::env::set_var("JCODE_NAMED_PROVIDER_PROFILE", "sushi");
    crate::env::set_var("JCODE_PROVIDER_PROFILE_ACTIVE", "1");
    let (named_base, named_requests) = spawn_recording_catalog();
    let config = format!(
        "[providers.sushi]\ntype = \"openai-compatible\"\nbase_url = \"{named_base}\"\nauth = \"none\"\ndefault_model = \"sushi-model\"\n"
    );
    std::fs::write(home.path().join("config.toml"), config).expect("write test config");
    crate::env::set_var("JCODE_OPENROUTER_API_BASE", &named_base);
    crate::env::set_var("JCODE_OPENROUTER_MODEL", "sushi-model");

    let plan = auth_test_choice_plan(
        &super::super::provider_init::ProviderChoice::OpenaiCompatible,
        None,
    )
    .await
    .expect("named profile choice plan");
    match plan {
        AuthTestChoicePlan::Run { model } => {
            assert!(model.is_none() || model.as_deref() == Some("sushi-model"));
        }
        AuthTestChoicePlan::Skip(detail) => panic!("unexpected skip: {detail}"),
    }
    assert!(
        wrong_requests.try_recv().is_err(),
        "generic endpoint must not be contacted"
    );
    assert!(
        named_requests.try_recv().is_err(),
        "configured default needs no discovery request"
    );
    assert_eq!(
        jcode_env::var("JCODE_OPENROUTER_API_BASE").ok().as_deref(),
        Some(named_base.as_str())
    );
}

#[tokio::test]
async fn auth_test_choice_plan_discovers_named_models_with_their_own_auth() {
    let _env_guard = crate::storage::lock_test_env();
    let _saved = SavedEnv::capture(&[
        "JCODE_HOME",
        "JCODE_NAMED_PROVIDER_PROFILE",
        "JCODE_PROVIDER_PROFILE_ACTIVE",
        "JCODE_OPENROUTER_API_BASE",
        "JCODE_OPENROUTER_MODEL",
        "JCODE_OPENROUTER_MODEL_CATALOG",
        "JCODE_OPENROUTER_ALLOW_NO_AUTH",
        "JCODE_OPENROUTER_API_KEY_NAME",
        "JCODE_OPENROUTER_ENV_FILE",
        "JCODE_OPENROUTER_AUTH_HEADER",
        "JCODE_OPENROUTER_AUTH_HEADER_NAME",
        "JCODE_OPENROUTER_CACHE_NAMESPACE",
        "JCODE_OPENAI_COMPAT_API_BASE",
        "JCODE_OPENAI_COMPAT_API_KEY_NAME",
        "JCODE_OPENAI_COMPAT_ENV_FILE",
        "JCODE_OPENAI_COMPAT_DEFAULT_MODEL",
        "JCODE_TEST_COMPAT_KEY",
        "JCODE_TEST_NAMED_KEY",
    ]);
    for auth in ["none", "header"] {
        let home = tempfile::tempdir().expect("isolated jcode home");
        crate::env::set_var("JCODE_HOME", home.path());
        let (named_base, requests) = spawn_recording_catalog();
        let (wrong_base, wrong_requests) = spawn_recording_catalog();
        let config = format!(
            "[providers.sushi]\ntype = \"openai-compatible\"\nbase_url = \"{named_base}\"\nauth = \"{auth}\"\nauth_header = \"x-test-token\"\napi_key_env = \"JCODE_TEST_NAMED_KEY\"\nmodel_catalog = true\n"
        );
        std::fs::write(home.path().join("config.toml"), config).expect("write test config");
        crate::env::set_var("JCODE_NAMED_PROVIDER_PROFILE", "sushi");
        crate::env::set_var("JCODE_PROVIDER_PROFILE_ACTIVE", "1");
        crate::env::set_var("JCODE_OPENROUTER_API_BASE", &named_base);
        crate::env::set_var("JCODE_OPENROUTER_MODEL_CATALOG", "1");
        crate::env::set_var("JCODE_OPENROUTER_CACHE_NAMESPACE", "sushi");
        crate::env::set_var("JCODE_OPENROUTER_API_KEY_NAME", "JCODE_TEST_NAMED_KEY");
        crate::env::set_var("JCODE_OPENROUTER_ENV_FILE", "isolated-named-auth-test.env");
        crate::env::set_var("JCODE_OPENROUTER_AUTH_HEADER", "api-key");
        crate::env::set_var("JCODE_OPENROUTER_AUTH_HEADER_NAME", "x-test-token");
        crate::env::remove_var("JCODE_OPENROUTER_MODEL");
        crate::env::set_var("JCODE_OPENAI_COMPAT_API_BASE", &wrong_base);
        crate::env::set_var("JCODE_OPENAI_COMPAT_API_KEY_NAME", "JCODE_TEST_COMPAT_KEY");
        crate::env::set_var("JCODE_OPENAI_COMPAT_ENV_FILE", "isolated-auth-test.env");
        crate::env::remove_var("JCODE_OPENAI_COMPAT_DEFAULT_MODEL");
        crate::env::set_var("JCODE_TEST_COMPAT_KEY", "generic-only");
        crate::env::set_var("JCODE_TEST_NAMED_KEY", "named-only");
        if auth == "none" {
            crate::env::set_var("JCODE_OPENROUTER_ALLOW_NO_AUTH", "1");
        } else {
            crate::env::remove_var("JCODE_OPENROUTER_ALLOW_NO_AUTH");
        }
        let plan = auth_test_choice_plan(
            &super::super::provider_init::ProviderChoice::OpenaiCompatible,
            None,
        )
        .await
        .expect("named catalog plan");
        match plan {
            AuthTestChoicePlan::Run { model } => assert_eq!(model.as_deref(), Some("sushi-model")),
            AuthTestChoicePlan::Skip(detail) => panic!("unexpected skip: {detail}"),
        }
        let request = requests
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("named endpoint request")
            .to_ascii_lowercase();
        assert!(request.starts_with("get /v1/models "), "{request}");
        assert!(
            !request.contains("generic-only"),
            "generic credential reached named endpoint"
        );
        if auth == "none" {
            assert!(!request.contains("authorization:"));
            assert!(!request.contains("x-test-token:"));
        } else {
            assert!(request.contains("x-test-token: named-only"), "{request}");
        }
        assert!(
            wrong_requests.try_recv().is_err(),
            "generic endpoint must not be contacted"
        );
    }
}

#[tokio::test]
async fn auth_test_choice_plan_skips_named_profile_without_models_or_catalog() {
    let _env_guard = crate::storage::lock_test_env();
    let _saved = SavedEnv::capture(&[
        "JCODE_HOME",
        "JCODE_NAMED_PROVIDER_PROFILE",
        "JCODE_PROVIDER_PROFILE_ACTIVE",
        "JCODE_OPENROUTER_CACHE_NAMESPACE",
        "JCODE_OPENAI_COMPAT_API_BASE",
        "JCODE_OPENAI_COMPAT_DEFAULT_MODEL",
        "JCODE_OPENAI_COMPAT_API_KEY_NAME",
        "JCODE_OPENAI_COMPAT_ENV_FILE",
        "JCODE_TEST_COMPAT_KEY",
    ]);
    let home = tempfile::tempdir().expect("isolated jcode home");
    crate::env::set_var("JCODE_HOME", home.path());
    let (named_base, named_requests) = spawn_recording_catalog();
    let (wrong_base, wrong_requests) = spawn_recording_catalog();
    let config = format!(
        "[providers.sushi]\ntype = \"openai-compatible\"\nbase_url = \"{named_base}\"\nauth = \"none\"\nmodel_catalog = false\n"
    );
    std::fs::write(home.path().join("config.toml"), config).expect("write test config");
    crate::env::set_var("JCODE_NAMED_PROVIDER_PROFILE", "sushi");
    crate::env::set_var("JCODE_PROVIDER_PROFILE_ACTIVE", "1");
    crate::env::set_var("JCODE_OPENAI_COMPAT_API_BASE", &wrong_base);
    crate::env::set_var("JCODE_OPENAI_COMPAT_API_KEY_NAME", "JCODE_TEST_COMPAT_KEY");
    crate::env::set_var("JCODE_OPENAI_COMPAT_ENV_FILE", "isolated-auth-test.env");
    crate::env::set_var("JCODE_TEST_COMPAT_KEY", "generic-only");
    crate::env::remove_var("JCODE_OPENAI_COMPAT_DEFAULT_MODEL");
    let plan = auth_test_choice_plan(
        &super::super::provider_init::ProviderChoice::OpenaiCompatible,
        None,
    )
    .await
    .expect("named profile plan");
    match plan {
        AuthTestChoicePlan::Skip(detail) => {
            assert!(detail.contains("sushi"));
            assert!(detail.contains("--model"));
        }
        AuthTestChoicePlan::Run { model } => panic!("unexpected model: {model:?}"),
    }
    assert!(
        named_requests.try_recv().is_err(),
        "disabled catalog must not be contacted"
    );
    assert!(
        wrong_requests.try_recv().is_err(),
        "generic endpoint must not be contacted"
    );
}

#[tokio::test]
async fn named_profile_model_override_takes_precedence() {
    let _env_guard = crate::storage::lock_test_env();
    let _saved = SavedEnv::capture(&["JCODE_NAMED_PROVIDER_PROFILE"]);
    crate::env::set_var("JCODE_NAMED_PROVIDER_PROFILE", "sushi");
    let choice = super::super::provider_init::ProviderChoice::OpenaiCompatible;
    let plan = auth_test_choice_plan_with_env_model(&choice, None, Some(" user-model "))
        .await
        .expect("environment model plan");
    assert!(
        matches!(plan, AuthTestChoicePlan::Run { model } if model.as_deref() == Some("user-model"))
    );
    let plan = auth_test_choice_plan_with_env_model(&choice, Some("cli-model"), Some("user-model"))
        .await
        .expect("explicit model plan");
    assert!(
        matches!(plan, AuthTestChoicePlan::Run { model } if model.as_deref() == Some("cli-model"))
    );
}
