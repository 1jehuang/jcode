use super::*;

/// Restores the environment the provider init tests touch, on drop, so a test
/// that clears or pins these keys cannot leak that into whatever runs next.
pub(super) struct ProviderInitEnvGuard(Vec<(String, Option<std::ffi::OsString>)>);

impl Drop for ProviderInitEnvGuard {
    fn drop(&mut self) {
        for (key, value) in self.0.drain(..) {
            match value {
                Some(value) => crate::env::set_var(&key, value),
                None => crate::env::remove_var(&key),
            }
        }
    }
}

const PROVIDER_INIT_ENV_KEYS: &[&str] = &[
    "JCODE_HOME",
    "JCODE_NON_INTERACTIVE",
    "JCODE_DEFERRED_AUTH_BOOTSTRAP",
    "JCODE_OPENROUTER_ALLOW_NO_AUTH",
    "JCODE_ANTIGRAVITY_CLI",
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "OPENROUTER_API_KEY",
    "GITHUB_TOKEN",
    "GEMINI_API_KEY",
    "CURSOR_API_KEY",
    "JCODE_RUNTIME_PROVIDER",
    "JCODE_ACTIVE_PROVIDER",
    "JCODE_INITIAL_PROVIDER_EXPLICIT",
];

pub(super) fn save_provider_init_env() -> ProviderInitEnvGuard {
    let mut saved: Vec<(String, Option<std::ffi::OsString>)> = PROVIDER_INIT_ENV_KEYS
        .iter()
        .map(|key| (key.to_string(), jcode_env::var_os(key)))
        .collect();
    for profile in crate::provider_catalog::openai_compatible_profiles() {
        saved.push((
            profile.api_key_env.to_string(),
            jcode_env::var_os(profile.api_key_env),
        ));
    }
    ProviderInitEnvGuard(saved)
}

pub(super) fn clear_openai_compatible_profile_keys() {
    for profile in crate::provider_catalog::openai_compatible_profiles() {
        crate::env::remove_var(profile.api_key_env);
    }
}

struct ServerlessTestEnv(Vec<(&'static str, Option<std::ffi::OsString>)>);

impl ServerlessTestEnv {
    fn new() -> Self {
        let keys = [
            crate::serverless_client::SERVERLESS_RUNTIME_ENV,
            crate::serverless_client::SERVERLESS_GRANT_ENV,
            crate::serverless_client::SERVERLESS_URL_ENV,
            crate::serverless_client::SERVERLESS_PROVIDER_ENV,
            crate::serverless_client::SERVERLESS_TENANT_ENV,
            crate::serverless_client::SERVERLESS_VAULT_KEYS_ENV,
            "JCODE_DEFERRED_AUTH_BOOTSTRAP",
            "JCODE_ANTIGRAVITY_CLI",
            "JCODE_NON_INTERACTIVE",
            "COPILOT_GITHUB_TOKEN",
            "JCODE_COPILOT_ALLOW_GH_AUTH_TOKEN",
            "GITHUB_TOKEN",
            "GH_TOKEN",
        ];
        let saved = keys
            .into_iter()
            .map(|key| (key, jcode_env::var_os(key)))
            .collect();
        for key in keys {
            crate::env::remove_var(key);
        }
        crate::env::set_var(
            crate::serverless_client::SERVERLESS_TENANT_ENV,
            "test-tenant",
        );
        // An invalid override is authoritative, keeping an ambient `agy` undetectable.
        crate::env::set_var("JCODE_ANTIGRAVITY_CLI", "/nonexistent-test-agy");
        Self(saved)
    }
}

impl Drop for ServerlessTestEnv {
    fn drop(&mut self) {
        for (key, value) in self.0.drain(..) {
            if let Some(value) = value {
                crate::env::set_var(key, value);
            } else {
                crate::env::remove_var(key);
            }
        }
        crate::config::invalidate_config_cache();
    }
}

#[tokio::test]
async fn serverless_run_and_serve_use_gateway_without_local_initialization() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let _env = ServerlessTestEnv::new();
    crate::env::set_var(
        crate::serverless_client::SERVERLESS_RUNTIME_ENV,
        "serverless",
    );
    crate::env::set_var(
        crate::serverless_client::SERVERLESS_GRANT_ENV,
        "synthetic-test-grant",
    );
    crate::env::set_var(
        crate::serverless_client::SERVERLESS_URL_ENV,
        "http://127.0.0.1:1",
    );
    crate::env::set_var("JCODE_RUNTIME_PROVIDER", "openai");
    for choice in [
        ProviderChoice::Openai,
        ProviderChoice::Claude,
        ProviderChoice::Auto,
    ] {
        let run = init_provider_for_run(&choice, None, false).await.unwrap();
        let serve = init_provider_for_serve(&choice, None).await.unwrap();
        for provider in [run, serve] {
            assert_eq!(provider.name(), "serverless");
            assert!(provider.owns_agent_loop());
            provider.set_model("openai:gpt-future").unwrap();
            assert_eq!(provider.model(), "gpt-future");
            assert_eq!(provider.name(), "serverless");
        }
    }
}

#[tokio::test]
async fn serverless_explicit_default_is_a_model_pin_even_on_the_same_route() {
    use crate::serverless_client::*;
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let _env = ServerlessTestEnv::new();
    crate::env::set_var(SERVERLESS_GRANT_ENV, "synthetic-test-grant");
    crate::env::set_var(SERVERLESS_URL_ENV, "http://127.0.0.1:1");
    crate::env::set_var(SERVERLESS_PROVIDER_ENV, "openai");
    crate::env::set_var(SERVERLESS_VAULT_KEYS_ENV, "openai:work,openai-api");
    for model in [None, Some(jcode_provider_core::DEFAULT_OPENAI_MODEL)] {
        let run = init_provider_for_run(&ProviderChoice::Auto, model, false)
            .await
            .unwrap();
        let serve = init_provider_for_serve(&ProviderChoice::Auto, model)
            .await
            .unwrap();
        for provider in [run, serve] {
            assert_eq!(provider.model(), jcode_provider_core::DEFAULT_OPENAI_MODEL);
            assert_eq!(provider.oauth_account_label().as_deref(), Some("work"));
            assert_eq!(provider.automatic_model_fallback(), model.is_none());
        }
    }
}

#[tokio::test]
async fn serverless_worker_defers_login_but_not_missing_runtime_turns() -> Result<()> {
    use crate::serverless_client::*;
    use tokio::io::{AsyncBufReadExt, BufReader};
    use tokio::time::{Duration, timeout};

    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new()?;
    let _env = ServerlessTestEnv::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    crate::env::set_var(
        SERVERLESS_URL_ENV,
        format!("http://{}", listener.local_addr()?),
    );
    crate::env::set_var(
        SERVERLESS_GRANT_ENV,
        "test-tenant:worker:9999999999.synthetic",
    );
    crate::env::set_var(SERVERLESS_PROVIDER_ENV, "worker");
    crate::env::set_var("JCODE_NON_INTERACTIVE", "1");
    crate::env::set_var("JCODE_DEFERRED_AUTH_BOOTSTRAP", "1");

    // A saved vault pin must not displace the worker transport, even after /model.
    let mut config = crate::config::Config::default();
    config.provider.default_model = Some("openai-oauth@work:gpt-future".into());
    config.save()?;
    assert!(ServerlessGatewayProvider::from_env().is_err());
    let daemon = init_provider_for_serve(&ProviderChoice::Auto, None).await?;
    let session = daemon.fork();
    session.set_session_id("worker-onboarding");
    let messages = [crate::message::Message::user("first turn")];
    let Err(error) = session.complete(&messages, &[], "", None).await else {
        panic!("a missing provider must fail locally, before starting a turn stream");
    };
    let detail = error.to_string();
    assert!(
        detail.contains("/login") && detail.contains("/model"),
        "{detail}"
    );
    assert!(
        timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );

    // Enable a keyless local profile and retry on this same daemon session.
    crate::env::set_var("JCODE_OPENAI_COMPAT_LOCAL_ENABLED", "1");
    session.on_auth_changed();
    session.set_model("ollama:llama3.2")?;
    assert_eq!(session.model(), "llama3.2");
    let _stream = session.complete(&messages, &[], "", None).await?;
    let mut request = String::new();
    timeout(Duration::from_secs(5), async {
        let (connection, _) = listener.accept().await?;
        BufReader::new(connection).read_line(&mut request).await
    })
    .await??;
    assert!(request.contains("/worker HTTP"), "{request}");
    Ok(())
}

#[tokio::test]
async fn serverless_worker_wraps_auto_gemini_and_explicit_local_inference() {
    use crate::serverless_client::*;
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let _env = ServerlessTestEnv::new();
    crate::env::set_var(SERVERLESS_RUNTIME_ENV, "serverless");
    crate::env::set_var(SERVERLESS_GRANT_ENV, "synthetic-test-grant");
    crate::env::set_var(SERVERLESS_URL_ENV, "http://127.0.0.1:1");
    crate::env::set_var(SERVERLESS_PROVIDER_ENV, "worker");
    crate::env::set_var("GEMINI_API_KEY", "synthetic-gemini-key");

    let run = init_provider_for_run(&ProviderChoice::Auto, None, false)
        .await
        .unwrap();
    assert!(run.model().starts_with("gemini-"), "{}", run.model());
    let serve = init_provider_for_serve(&ProviderChoice::Ollama, Some("llama3.2"))
        .await
        .unwrap();
    let quiet = init_provider_quiet(&ProviderChoice::Gemini, Some("gemini-2.5-flash"))
        .await
        .unwrap();
    assert_eq!(serve.model(), "llama3.2");
    assert_eq!(quiet.model(), "gemini-2.5-flash");
    for provider in [run, serve, quiet] {
        assert_eq!(provider.name(), "serverless");
        assert!(provider.owns_agent_loop());
    }
    assert_eq!(
        jcode_env::var(SERVERLESS_RUNTIME_ENV).unwrap(),
        "serverless"
    );
    assert_eq!(jcode_env::var(SERVERLESS_PROVIDER_ENV).unwrap(), "worker");
    assert_eq!(
        jcode_env::var(SERVERLESS_GRANT_ENV).unwrap(),
        "synthetic-test-grant"
    );
}

#[tokio::test]
async fn serverless_run_and_serve_fail_closed_without_grant() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let _env = ServerlessTestEnv::new();
    crate::env::set_var(
        crate::serverless_client::SERVERLESS_RUNTIME_ENV,
        "serverless",
    );
    crate::env::set_var(crate::serverless_client::SERVERLESS_PROVIDER_ENV, "worker");
    for grant in [None, Some(""), Some("  ")] {
        if let Some(grant) = grant {
            crate::env::set_var(crate::serverless_client::SERVERLESS_GRANT_ENV, grant);
        } else {
            crate::env::remove_var(crate::serverless_client::SERVERLESS_GRANT_ENV);
        }
        let run = init_provider_for_run(&ProviderChoice::Auto, None, false).await;
        let serve = init_provider_for_serve(&ProviderChoice::Auto, None).await;
        for result in [run, serve] {
            let error = result
                .err()
                .expect("missing grant must not initialize local inference");
            assert!(
                error
                    .to_string()
                    .contains("refusing local provider initialization")
            );
        }
    }
}

#[tokio::test]
async fn serverless_run_and_serve_reject_model_overrides_instead_of_changing_defaults() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let _env = ServerlessTestEnv::new();
    crate::env::set_var(
        crate::serverless_client::SERVERLESS_RUNTIME_ENV,
        "serverless",
    );
    crate::env::set_var(
        crate::serverless_client::SERVERLESS_GRANT_ENV,
        "synthetic-test-grant",
    );
    crate::env::set_var(
        crate::serverless_client::SERVERLESS_URL_ENV,
        "http://127.0.0.1:1",
    );
    for model in ["unknown:gpt-future", "openai:", "claude:bad\nmodel"] {
        let run = init_provider_for_run(&ProviderChoice::Auto, Some(model), false).await;
        let serve = init_provider_for_serve(&ProviderChoice::Auto, Some(model)).await;
        for result in [run, serve] {
            let error = result
                .err()
                .expect("unsupported exact model/account route must fail");
            assert!(
                error
                    .to_string()
                    .contains("could not select requested model")
            );
            assert!(
                error
                    .to_string()
                    .contains("no local provider was initialized")
            );
        }
    }
}

const ANTIGRAVITY_CHILD_ENV: &str = "JCODE_TEST_SERVERLESS_ANTIGRAVITY_CHILD";

#[test]
fn serverless_test_env_ignores_an_installed_antigravity_cli() {
    if jcode_env::var_os(ANTIGRAVITY_CHILD_ENV).is_none() {
        let bin = tempfile::tempdir().expect("fake agy dir");
        let agy = bin
            .path()
            .join(if cfg!(windows) { "agy.exe" } else { "agy" });
        std::fs::write(&agy, "#!/bin/sh\nexit 0\n").expect("write fake agy");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o755))
                .expect("chmod fake agy");
        }
        let path = std::env::join_paths(std::iter::once(bin.path().to_path_buf()).chain(
            std::env::split_paths(&jcode_env::var_os("PATH").unwrap_or_default()),
        ))
        .expect("join PATH");
        // The harness only names the test thread when it runs tests on
        // worker threads, so `--test-threads=1` would yield `main` and the
        // `--exact` filter would match nothing.
        let name = "cli::provider_init::tests::provider_init_serverless_tests::\
                    serverless_test_env_ignores_an_installed_antigravity_cli";
        let output = jcode_env::command(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env(ANTIGRAVITY_CHILD_ENV, "1")
            .env_remove("JCODE_ANTIGRAVITY_CLI")
            .env("PATH", path)
            .output()
            .expect("run isolated serverless env test");
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "child test did not run:\n{}",
            String::from_utf8_lossy(&output.stdout)
        );
        return;
    }

    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let _env = ServerlessTestEnv::new();
    assert!(!auth::antigravity::official_cli_available());
}
