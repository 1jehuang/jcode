use super::*;

struct ServerlessTestEnv(Vec<(&'static str, Option<std::ffi::OsString>)>);

impl ServerlessTestEnv {
    fn new() -> Self {
        let keys = [
            crate::serverless_client::SERVERLESS_RUNTIME_ENV,
            crate::serverless_client::SERVERLESS_GRANT_ENV,
            crate::serverless_client::SERVERLESS_URL_ENV,
            crate::serverless_client::SERVERLESS_PROVIDER_ENV,
            crate::serverless_client::SERVERLESS_TENANT_ENV,
        ];
        let saved = keys
            .into_iter()
            .map(|key| (key, jcode_env::var_os(key)))
            .collect();
        for key in keys {
            crate::env::remove_var(key);
        }
        // Production from_env() fails without a tenant, mirroring the grant
        // exchange which publishes the tenant id alongside the grant.
        crate::env::set_var(
            crate::serverless_client::SERVERLESS_TENANT_ENV,
            "synthetic-test-tenant",
        );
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
            provider
                .set_model("openai:gpt-future")
                .expect("exact model routes are now honored on the gateway");
            assert_eq!(provider.model(), "gpt-future");
            assert_eq!(provider.name(), "serverless");
        }
    }
}

#[tokio::test]
async fn serverless_run_and_serve_fail_closed_without_grant() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let _env = ServerlessTestEnv::new();
    crate::env::set_var(
        crate::serverless_client::SERVERLESS_RUNTIME_ENV,
        "serverless",
    );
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
async fn serverless_run_and_serve_honor_requested_exact_model_routes() {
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
    for (model, expected_label, expected_method) in [
        ("openai:gpt-future", None, None),
        (
            "openai-oauth@work:gpt-future",
            Some("work"),
            Some("openai-oauth@work"),
        ),
        ("claude-opus-future", None, None),
    ] {
        let expected_label = expected_label.map(str::to_string);
        let expected_method = expected_method.map(str::to_string);
        let run = init_provider_for_run(&ProviderChoice::Auto, Some(model), false)
            .await
            .expect("exact model route must initialize the serverless provider");
        let serve = init_provider_for_serve(&ProviderChoice::Auto, Some(model))
            .await
            .expect("exact model route must initialize the serverless provider");
        for provider in [run, serve] {
            assert_eq!(provider.name(), "serverless");
            assert_eq!(
                provider.model(),
                model.rsplit(':').next().unwrap(),
                "the requested exact model route must be preserved"
            );
            assert_eq!(
                provider.oauth_account_label(),
                expected_label,
                "the requested account must be preserved"
            );
            assert_eq!(
                provider.active_route_api_method(),
                expected_method,
                "the requested api method must be preserved"
            );
        }
    }
}
