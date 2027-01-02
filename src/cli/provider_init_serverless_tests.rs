use super::*;
use crate::auth::{grok_build, lifecycle, test_sandbox::AuthTestSandbox};
use crate::provider::RouteSelection;
use tokio::net::TcpListener;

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

async fn native_session(
    sandbox: &AuthTestSandbox,
) -> Result<(ServerlessTestEnv, Arc<dyn Provider>)> {
    use crate::serverless_client::*;
    let mut env = ServerlessTestEnv::new();
    // Desktop discovery also checks these sources outside JCODE_HOME.
    for key in [
        "HOME",
        "GROK_HOME",
        "GROK_DEPLOYMENT_KEY",
        grok_build::CLI_CHAT_PROXY_BASE_URL_ENV,
        "JCODE_ANTIGRAVITY_CLI",
        "JCODE_API_KEY",
        "JCODE_SUBSCRIPTION_ACTIVE",
        "JCODE_SERVERLESS_VAULT_READ_ONLY",
        "JCODE_MOBILE_EXECUTION",
        "JCODE_FORCE_PRICING_REFRESH",
        "JCODE_DISABLE_PRICING_REFRESH",
        "JCODE_ALLOW_CODEX_LEGACY_AUTH",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "ANTHROPIC_AUTH_TOKEN",
        "JCODE_BEDROCK_ENABLE",
        "JCODE_BEDROCK_REGION",
        "AWS_REGION",
        "AWS_DEFAULT_REGION",
    ] {
        env.0.push((key, jcode_env::var_os(key)));
        crate::env::remove_var(key);
    }
    crate::env::set_var("HOME", sandbox.root());
    crate::env::set_var("GROK_HOME", sandbox.external_dir());
    crate::env::set_var("JCODE_ANTIGRAVITY_CLI", sandbox.root().join("missing-agy"));
    crate::env::set_var("JCODE_DISABLE_PRICING_REFRESH", "1");
    crate::env::set_var(SERVERLESS_RUNTIME_ENV, "serverless");
    crate::env::set_var(
        SERVERLESS_GRANT_ENV,
        "test-tenant:openai:9999999999.synthetic",
    );
    crate::env::set_var(SERVERLESS_URL_ENV, "http://127.0.0.1:1");
    crate::env::set_var(SERVERLESS_PROVIDER_ENV, "openai");
    crate::env::set_var(SERVERLESS_VAULT_KEYS_ENV, "openai:work");
    let session = init_provider_for_serve(&ProviderChoice::Auto, None)
        .await?
        .fork();
    assert_eq!(session.name(), "serverless");
    assert_eq!(
        session.active_route_api_method().as_deref(),
        Some("openai-oauth@work")
    );
    Ok((env, session))
}

async fn local_catalog(base_env: &str) -> Result<TcpListener> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    crate::env::set_var(base_env, format!("http://{}/v1", listener.local_addr()?));
    Ok(listener)
}

// Serve only the expected catalog GET. Bound both halves so a missing request
// or a stalled refresh fails the test without leaving a listener task behind.
async fn with_catalog<T>(
    listener: &TcpListener,
    model: Option<&str>,
    operation: impl Future<Output = T>,
) -> Result<T> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::time::{Duration, timeout};
    let respond = async {
        let (mut socket, _) = listener.accept().await?;
        let mut reader = BufReader::new(&mut socket);
        let mut request = String::new();
        while !request.ends_with("\r\n\r\n") && reader.read_line(&mut request).await? != 0 {}
        assert!(request.starts_with("GET /v1/models "));
        let (status, body) = match model {
            Some(id) if id.starts_with("grok-") => {
                assert!(
                    request
                        .lines()
                        .any(|h| h.eq_ignore_ascii_case("authorization: Bearer synthetic-grok"))
                );
                (
                    "200 OK",
                    serde_json::json!({"data":[{"model":id}]}).to_string(),
                )
            }
            Some(id) => (
                "200 OK",
                serde_json::json!({"data":[{"id":id}]}).to_string(),
            ),
            None => ("503 Service Unavailable", "{}".into()),
        };
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(response.as_bytes()).await
    };
    let (response, result) = timeout(Duration::from_secs(5), async {
        tokio::join!(respond, operation)
    })
    .await
    .context("expected a local /v1/models request and completed refresh")?;
    response?;
    Ok(result)
}

async fn notify_login(session: &dyn Provider, id: &str) -> lifecycle::AuthActivationResult {
    let activation = lifecycle::activate_auth_change(&lifecycle::AuthActivationRequest::new(
        None,
        Some(crate::protocol::AuthChanged::new(id)),
    ));
    session.on_provider_login(activation.provider_id.as_deref());
    while session.auth_model_refresh_pending() {
        tokio::task::yield_now().await;
    }
    activation
}

fn picker_route(session: &dyn Provider, spec: &str) -> Result<RouteSelection> {
    let catalog = session.model_catalog_snapshot();
    let selection = catalog
        .model_routes
        .iter()
        .filter(|row| row.available)
        .map(RouteSelection::from_model_route)
        .find(|route| route.routed_model_spec() == spec)
        .with_context(|| format!("missing selectable picker route {spec}"))?;
    assert!(catalog.available_models.contains(&selection.model));
    Ok(selection)
}

fn switch_back_to_native(session: &dyn Provider, original: &str) -> Result<()> {
    assert!(session.owns_agent_loop());
    let native = picker_route(session, &format!("openai-oauth@work:{original}"))?;
    session.set_route_selection(&native)?;
    assert_eq!(session.model(), original);
    assert_eq!(
        session.active_route_api_method().as_deref(),
        Some("openai-oauth@work")
    );
    assert_eq!(session.oauth_account_label().as_deref(), Some("work"));
    Ok(())
}

#[tokio::test]
async fn serverless_native_session_grok_login_and_live_catalog_refresh() -> Result<()> {
    use grok_build::{OAUTH_CLIENT_ID, OAUTH_ISSUER};
    let sandbox = AuthTestSandbox::new()?;
    let (_env, session) = native_session(&sandbox).await?;
    let sibling = session.fork();
    let session = session.as_ref();
    let original = session.model();
    let before = session.model_routes();
    assert!(
        !before
            .iter()
            .any(|r| r.available && r.api_method == "grok-build-acp")
    );

    let http = local_catalog(grok_build::CLI_CHAT_PROXY_BASE_URL_ENV).await?;
    let oidc = serde_json::json!({
        (format!("{OAUTH_ISSUER}::{OAUTH_CLIENT_ID}")): {
            "key":"synthetic-grok", "auth_mode":"oidc", "expires_at":"2999-01-01T00:00:00Z"
        }
    });
    std::fs::write(sandbox.external_dir().join("auth.json"), oidc.to_string())?;
    let notify = notify_login(session, "grok-build");
    let login = with_catalog(&http, Some("grok-99.8"), notify).await?;
    let suggested = lifecycle::provider_model_to_select_after_auth(
        &login,
        Some(&original),
        &session.model_routes(),
    )
    .context("Grok login should offer a model")?;
    let spec = login.model_switch_request(session.name(), &suggested);
    assert_eq!(spec, "grok-build:grok-99.8");
    session.set_model(&spec)?;
    assert_eq!(session.model(), "grok-99.8");
    let report = lifecycle::validate_catalog_invariants(
        &login,
        Some(&session.model()),
        &session.model_routes(),
    );
    assert!(report.ok(), "{report:?}");
    assert!(
        !lifecycle::validate_catalog_invariants(
            &login,
            Some("not-in-the-catalog"),
            &session.model_routes()
        )
        .ok()
    );
    assert_eq!(
        session.active_route_api_method().as_deref(),
        Some("grok-build-acp")
    );
    assert_eq!(sibling.model(), original);
    assert_eq!(sibling.oauth_account_label().as_deref(), Some("work"));
    picker_route(sibling.as_ref(), &spec)?;
    let resumed = sibling.fork();
    crate::provider::restore_session_model(
        resumed.as_ref(),
        "grok-99.8",
        Some("serverless"),
        Some("grok-build-acp"),
        false,
    )?;
    assert_eq!(
        resumed.active_route_api_method(),
        session.active_route_api_method()
    );
    let fork = session.fork();

    // No local OpenAI token exists for the inactive vault-only account. Its
    // failure must not turn a successful desktop refresh into a UI error.
    with_catalog(&http, Some("grok-99.9"), session.refresh_model_catalog()).await??;
    let fresh = picker_route(session, "grok-build:grok-99.9")?;
    // Do not select it yet: keeping the current model alone would mask cache loss.
    let failed = with_catalog(&http, None, session.refresh_model_catalog()).await?;
    let err = failed.expect_err("failure of the selected desktop catalog must be reported");
    assert!(err.to_string().contains("grok-build"), "{err}");
    let retained = picker_route(session, &fresh.routed_model_spec())?;
    session.set_route_selection(&retained)?;
    assert_eq!(session.model(), "grok-99.9");
    assert_eq!(fork.model(), "grok-99.8");
    assert!(session.set_model("missing-profile:gpt-5.4").is_err());
    assert_eq!(session.model(), "grok-99.9");
    switch_back_to_native(session, &original)
}

#[tokio::test]
async fn serverless_native_session_also_discovers_a_keyless_desktop_login() -> Result<()> {
    let sandbox = AuthTestSandbox::new()?;
    let (_env, session) = native_session(&sandbox).await?;
    let session = session.as_ref();
    let original = session.model();
    // Unlike the fixed Ollama port this endpoint cannot reach a real local runner.
    let http = local_catalog("JCODE_OPENAI_COMPAT_API_BASE").await?;
    let notify = notify_login(session, "openai-compatible");
    with_catalog(&http, Some("local-future"), notify).await?;
    let local = picker_route(session, "openai-compatible:local-future")?;
    let mut stale = local.clone();
    stale.model = original.clone();
    assert!(session.set_route_selection(&stale).is_err());
    assert_eq!(session.oauth_account_label().as_deref(), Some("work"));
    assert_eq!(session.model(), original);
    session.set_route_selection(&local)?;
    assert_eq!(session.model(), "local-future");
    switch_back_to_native(session, &original)?;

    crate::env::set_var("JCODE_SERVERLESS_VAULT_READ_ONLY", "1");
    let mobile = crate::serverless_client::ServerlessGatewayProvider::from_env()?;
    mobile.on_provider_login(Some("openai-compatible"));
    assert!(!mobile.auth_model_refresh_pending());
    assert!(
        !mobile
            .model_routes()
            .iter()
            .any(|r| r.api_method == local.api_method)
    );
    assert!(mobile.set_route_selection(&local).is_err());
    assert!(mobile.set_model("openai-compatible:local-future").is_err());
    Ok(())
}

#[tokio::test]
async fn serverless_worker_credentials_stay_local_even_with_native_keys() -> Result<()> {
    use crate::serverless_client::*;
    let _sandbox = AuthTestSandbox::new()?;
    let _env = ServerlessTestEnv::new();
    let _keys = [
        jcode_env::EnvVarGuard::set("ANTHROPIC_API_KEY", "synthetic-anthropic"),
        jcode_env::EnvVarGuard::set("GEMINI_API_KEY", "synthetic-gemini"),
        jcode_env::EnvVarGuard::set("OPENROUTER_API_KEY", "synthetic-openrouter"),
        jcode_env::EnvVarGuard::set("GROK_DEPLOYMENT_KEY", "synthetic-grok"),
    ];
    let (credentials, keys) = collect_local_byok_credentials_with_keys();
    assert_eq!(
        credentials.get("anthropic").map(String::as_str),
        Some("synthetic-anthropic")
    );
    assert_eq!(keys, ["anthropic-api"]);
    assert_eq!(credentials.len(), 1);
    Ok(())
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
