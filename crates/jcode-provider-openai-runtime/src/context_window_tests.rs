use super::*;

struct EndpointEnv(Vec<(&'static str, Option<std::ffi::OsString>)>);
impl EndpointEnv {
    fn new() -> Self {
        Self(
            [
                "JCODE_OPENAI_API_BASE",
                "OPENAI_BASE_URL",
                "OPENAI_API_BASE",
            ]
            .into_iter()
            .map(|key| {
                let old = std::env::var_os(key);
                jcode_base::env::remove_var(key);
                (key, old)
            })
            .collect(),
        )
    }
}
impl Drop for EndpointEnv {
    fn drop(&mut self) {
        for (key, old) in self.0.drain(..) {
            match old {
                Some(value) => jcode_base::env::set_var(key, value),
                None => jcode_base::env::remove_var(key),
            }
        }
    }
}
fn context_catalog(scope: &str, model: &str, limit: usize) {
    let mut catalog = jcode_base::provider::OpenAIModelCatalog::default();
    catalog.available_models.push(model.into());
    catalog.context_limits.insert(model.into(), limit);
    jcode_base::provider::persist_openai_model_catalog_for_scope(scope, &catalog);
}
fn api_credentials() -> CodexCredentials {
    CodexCredentials {
        access_token: "sk-context-fixture-not-real".into(),
        refresh_token: String::new(),
        expires_at: None,
        id_token: None,
        account_id: None,
    }
}

#[tokio::test]
async fn context_window_isolates_loaded_accounts_api_forks_and_lock_contention() {
    let _lock = jcode_base::storage::lock_test_env();
    let _sandbox = AccountSandbox::new();
    let _env = EndpointEnv::new();
    let a = save_account("context-a", "fixture-a", "refresh-a", "id-a");
    let b = save_account("context-b", "fixture-b", "refresh-b", "id-b");
    let model = "gpt-6-context-account-regression";
    context_catalog(&a, model, 500_000);
    context_catalog(&b, model, 900_000);
    jcode_base::provider::populate_context_limits(HashMap::from([(model.into(), 123_000)]));
    jcode_base::auth::codex::set_active_account(&a).unwrap();
    let provider =
        OpenAIProvider::new(jcode_base::auth::codex::load_credentials_for_account(&a).unwrap());
    *provider.model.write().await = model.into();
    assert_eq!(provider.context_window(), 500_000);
    jcode_base::auth::codex::set_active_account(&b).unwrap();
    assert_eq!(provider.context_window(), 500_000);
    assert_eq!(provider.fork().context_window(), 500_000);
    provider.set_oauth_account(Some(&b)).unwrap();
    assert_eq!(provider.context_window(), 900_000);
    let guard = provider.credentials.write().await;
    assert_eq!(provider.context_window(), 1_000_000);
    drop(guard);
    jcode_base::env::set_var("OPENAI_API_KEY", &api_credentials().access_token);
    jcode_base::env::set_var("JCODE_RUNTIME_PROVIDER", "openai-api");
    let api = OpenAIProvider::new(api_credentials());
    assert!(!OpenAIProvider::is_chatgpt_mode(
        &*api.credentials.read().await
    ));
    *api.model.write().await = model.into();
    assert_eq!(api.context_window(), 1_000_000);
    // Auto mode honors these unmatched loaded credentials. The sandbox's
    // forced OAuth mode otherwise intentionally reloads the active account.
    jcode_base::env::remove_var("JCODE_RUNTIME_PROVIDER");
    let unknown = OpenAIProvider::new(CodexCredentials {
        access_token: "unmatched-fixture".into(),
        refresh_token: "unmatched-refresh".into(),
        expires_at: None,
        id_token: None,
        account_id: None,
    });
    *unknown.model.write().await = model.into();
    assert_eq!(unknown.context_window(), 1_000_000);
}

#[tokio::test]
async fn context_window_isolates_endpoint_catalogs_and_preserves_default_scope() {
    let _lock = jcode_base::storage::lock_test_env();
    let _sandbox = AccountSandbox::new();
    let _env = EndpointEnv::new();
    let credentials = api_credentials();
    let model = "gpt-6-context-endpoint-regression";
    let default_scope = OpenAIProvider::catalog_scope_for(&credentials);
    assert!(!default_scope.contains("endpoint"));
    context_catalog(&default_scope, model, 600_000);
    let provider = OpenAIProvider::new(credentials.clone());
    *provider.model.write().await = model.into();
    assert_eq!(provider.context_window(), 600_000);
    jcode_base::env::set_var(
        "JCODE_OPENAI_API_BASE",
        "https://endpoint-a.example.test/v1",
    );
    let a_scope = OpenAIProvider::catalog_scope_for(&credentials);
    assert_ne!(default_scope, a_scope);
    assert!(!a_scope.contains(&credentials.access_token));
    assert_eq!(provider.context_window(), 1_000_000);
    context_catalog(&a_scope, model, 40_000);
    assert_eq!(provider.context_window(), 40_000);
    jcode_base::env::set_var(
        "JCODE_OPENAI_API_BASE",
        "https://endpoint-b.example.test/v1",
    );
    assert_ne!(a_scope, OpenAIProvider::catalog_scope_for(&credentials));
    assert_eq!(provider.context_window(), 1_000_000);
    jcode_base::env::remove_var("JCODE_OPENAI_API_BASE");
    assert_eq!(provider.context_window(), 600_000);
}

#[tokio::test]
async fn context_window_configured_limits_are_explicit_endpoint_scoped_overrides() {
    let _lock = jcode_base::storage::lock_test_env();
    let _sandbox = AccountSandbox::new();
    let _env = EndpointEnv::new();
    let model = "audit-future-context-model";
    let provider = OpenAIProvider::new(api_credentials());
    *provider.model.write().await = model.into();
    let scope = OpenAIProvider::catalog_scope_for(&api_credentials());
    context_catalog(&scope, model, 64_000);
    std::fs::write(
        jcode_base::config::Config::path().unwrap(),
        format!(
            r#"
[providers.explicit]
base_url = "https://api.openai.com/v1/"
[[providers.explicit.models]]
id = "{model}"
context_window = 32768
[providers.unrelated]
base_url = "https://other.example.test/v1"
[[providers.unrelated.models]]
id = "{model}"
context_window = 8192
"#
        ),
    )
    .unwrap();
    assert_eq!(provider.context_window(), 32_768);
    jcode_base::env::set_var("JCODE_OPENAI_API_BASE", "https://other.example.test/v1");
    assert_eq!(provider.context_window(), 8192);
    jcode_base::env::set_var("JCODE_OPENAI_API_BASE", "https://unknown.example.test/v1");
    assert_eq!(
        provider.context_window(),
        jcode_provider_core::DEFAULT_CONTEXT_LIMIT
    );
    // The custom API endpoint must not redirect OAuth configuration lookups.
    let account = save_account(
        "context-config",
        "fixture-config",
        "refresh-config",
        "id-config",
    );
    context_catalog(&account, model, 48_000);
    let oauth = OpenAIProvider::new(
        jcode_base::auth::codex::load_credentials_for_account(&account).unwrap(),
    );
    *oauth.model.write().await = model.into();
    assert_eq!(oauth.context_window(), 48_000);
}
