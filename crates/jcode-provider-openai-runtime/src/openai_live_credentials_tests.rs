use super::*;
use jcode_base::auth::{codex, test_sandbox::AuthTestSandbox};

struct EnvGuard(&'static str, Option<std::ffi::OsString>);
impl EnvGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let previous = jcode_env::var_os(key);
        jcode_base::env::set_var(key, value);
        Self(key, previous)
    }
}
impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.1 {
            Some(value) => jcode_base::env::set_var(self.0, value),
            None => jcode_base::env::remove_var(self.0),
        }
    }
}
pub(crate) struct TestEnv {
    _guards: Vec<EnvGuard>,
    sandbox: AuthTestSandbox,
    previous_override: Option<String>,
}
impl TestEnv {
    pub(crate) fn new() -> Self {
        let sandbox = AuthTestSandbox::new().unwrap();
        let previous_override = codex::get_active_account_override();
        codex::set_active_account_override(None);
        Self {
            _guards: vec![
                EnvGuard::set("HOME", sandbox.root()),
                EnvGuard::set("CODEX_HOME", sandbox.root().join("codex")),
                EnvGuard::set("JCODE_GLOBAL_HOME", sandbox.root().join("global")),
                EnvGuard::set("JCODE_TEST_SESSION", "1"),
                EnvGuard::set("JCODE_TRUSTED_EXTERNAL_AUTH_SOURCES", ""),
                EnvGuard::set("JCODE_ALLOW_CODEX_LEGACY_AUTH", "1"),
                EnvGuard::set("JCODE_RUNTIME_PROVIDER", "openai-oauth"),
            ],
            sandbox,
            previous_override,
        }
    }
    fn external(&self, token: &str) {
        let path = codex::legacy_auth_file_path().unwrap();
        assert!(path.starts_with(self.sandbox.root()));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        jcode_base::storage::write_json_secret(
            &path,
            &serde_json::json!({"tokens": {
                "access_token":token, "refresh_token":format!("{token}-refresh"),
                "account_id":"external-workspace", "expires_at":future_expiry()
            }}),
        )
        .unwrap();
    }
}
impl Drop for TestEnv {
    fn drop(&mut self) {
        codex::set_active_account_override(self.previous_override.take());
    }
}
fn future_expiry() -> i64 {
    chrono::Utc::now().timestamp_millis() + 3_600_000
}
fn save(label: &str, token: &str, workspace: &str) -> String {
    codex::upsert_account(codex::OpenAiAccount {
        record_id: None,
        label: label.into(),
        access_token: token.into(),
        refresh_token: format!("{token}-refresh"),
        account_id: Some(workspace.into()),
        expires_at: Some(future_expiry()),
        id_token: None,
        email: None,
    })
    .unwrap()
}
fn rotate(label: &str, token: &str) {
    codex::update_account_tokens(
        label,
        token,
        &format!("{token}-refresh"),
        None,
        None,
        Some(future_expiry()),
    )
    .unwrap();
}
fn response(token: &str) -> oauth::OAuthTokens {
    oauth::OAuthTokens {
        access_token: token.into(),
        refresh_token: format!("{token}-refresh"),
        expires_at: future_expiry(),
        id_token: None,
        scopes: Vec::new(),
    }
}
fn provider() -> OpenAIProvider {
    // Keep constructor model/usage prefetch outside an async runtime.
    std::thread::spawn(|| OpenAIProvider::new(codex::load_oauth_credentials().unwrap()))
        .join()
        .unwrap()
}
async fn token(provider: &OpenAIProvider) -> String {
    openai_access_token(
        provider.credential_mode_snapshot(),
        provider.oauth_account_scope(),
        &provider.credentials,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn same_label_relogin_reaches_independent_and_copied_caches() {
    let _env = TestEnv::new();
    let label = save("work", "old", "work-id");
    let sessions = [provider(), provider()];
    let copied = Arc::new(RwLock::new(sessions[0].credentials.read().await.clone()));
    save(&label, "replacement", "work-id");
    for session in &sessions {
        assert_eq!(token(session).await, "replacement");
    }
    assert_eq!(
        openai_access_token(
            jcode_provider_core::CredentialMode::Auto,
            jcode_provider_core::AccountScope::Legacy,
            &copied
        )
        .await
        .unwrap(),
        "replacement"
    );
    assert_eq!(
        sessions[0].credentials.read().await.account_id.as_deref(),
        Some("work-id")
    );
}

#[tokio::test]
async fn default_switch_follows_current_login_while_explicit_binding_stays_selected() {
    let _env = TestEnv::new();
    let first = save("first", "first-token", "first-id");
    let second = save("second", "second-token", "second-id");
    codex::set_active_account(&first).unwrap();
    let unbound = provider();
    let bound = provider();
    bound.set_oauth_account(Some(&first)).unwrap();
    codex::set_active_account(&second).unwrap();
    assert_eq!(token(&unbound).await, "second-token");
    assert_eq!(token(&bound).await, "first-token");
    assert_eq!(
        unbound.credentials.read().await.account_id.as_deref(),
        Some("second-id")
    );
}

#[tokio::test]
async fn source_is_reread_after_waiting_for_the_cache_lock() {
    let _env = TestEnv::new();
    let label = save("work", "old", "work-id");
    let session = provider();
    let guard = session.credentials.read().await;
    let cache = Arc::clone(&session.credentials);
    let task = tokio::spawn(async move {
        openai_access_token(
            jcode_provider_core::CredentialMode::Auto,
            jcode_provider_core::AccountScope::Legacy,
            &cache,
        )
        .await
    });
    tokio::task::yield_now().await;
    rotate(&label, "latest");
    drop(guard);
    assert_eq!(task.await.unwrap().unwrap(), "latest");
}

#[tokio::test]
async fn deferred_reload_reads_latest_file_and_current_binding() {
    let _env = TestEnv::new();
    let first = save("first", "first-token", "first-id");
    let second = save("second", "second-token", "second-id");
    codex::set_active_account(&first).unwrap();
    let session = provider();
    let guard = session.credentials.write().await;
    session.reload_credentials_now();
    tokio::task::yield_now().await;
    rotate(&second, "latest");
    *session.oauth_account.write().unwrap() = jcode_provider_core::AccountScope::Pinned(
        jcode_base::auth::account_pins::openai_pin(&second).unwrap(),
    );
    drop(guard);
    tokio::time::timeout(Duration::from_secs(2), async {
        while session.credentials.read().await.access_token != "latest" {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        session.credentials.read().await.account_id.as_deref(),
        Some("second-id")
    );
}

#[tokio::test]
async fn forced_refresh_adopts_replacement_without_rotating_old_grant() {
    let _env = TestEnv::new();
    let label = save("work", "old", "work-id");
    let session = provider();
    save(&label, "new", "new-id");
    let bearer = force_refresh_openai_token(
        jcode_provider_core::CredentialMode::Auto,
        &session.credentials,
        "old-refresh",
        jcode_provider_core::AccountScope::Legacy,
    )
    .await
    .unwrap();
    assert_eq!(bearer, "new");
    assert_eq!(
        session.credentials.read().await.account_id.as_deref(),
        Some("new-id")
    );
}

#[tokio::test]
async fn completed_refresh_cannot_overwrite_login_replaced_on_disk_without_reload() {
    let _env = TestEnv::new();
    let label = save("work", "old", "old-id");
    let session = provider();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let cache = Arc::clone(&session.credentials);
    let task = tokio::spawn(async move {
        refresh_and_commit_openai_tokens(
            jcode_provider_core::CredentialMode::Auto,
            &cache,
            "old-refresh",
            jcode_provider_core::AccountScope::Legacy,
            async move {
                started_tx.send(()).unwrap();
                release_rx.await.unwrap();
                Ok(response("old-rotated"))
            },
        )
        .await
    });
    started_rx.await.unwrap();
    save(&label, "replacement", "new-id");
    release_tx.send(()).unwrap();
    assert_eq!(task.await.unwrap().unwrap(), "replacement");
    let cached = session.credentials.read().await;
    assert_eq!(cached.refresh_token, "replacement-refresh");
    assert_eq!(cached.account_id.as_deref(), Some("new-id"));
}

#[tokio::test]
async fn failed_stale_refresh_can_use_new_login_but_unchanged_failure_stays_an_error() {
    let _env = TestEnv::new();
    let label = save("work", "old", "old-id");
    let session = provider();
    let replacement = label.clone();
    let bearer = refresh_and_commit_openai_tokens(
        jcode_provider_core::CredentialMode::Auto,
        &session.credentials,
        "old-refresh",
        jcode_provider_core::AccountScope::Legacy,
        async move {
            save(&replacement, "new", "new-id");
            anyhow::bail!("old grant rejected")
        },
    )
    .await
    .unwrap();
    assert_eq!(bearer, "new");
    let error = refresh_and_commit_openai_tokens(
        jcode_provider_core::CredentialMode::Auto,
        &session.credentials,
        "new-refresh",
        jcode_provider_core::AccountScope::Legacy,
        async { anyhow::bail!("current grant rejected") },
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("current grant rejected"));
}

#[tokio::test]
async fn external_rotations_survive_unchanged_source_and_adopt_external_relogin() {
    let env = TestEnv::new();
    env.external("external-old");
    let session = provider();
    for (old, new) in [
        ("external-old", "rotated-one"),
        ("rotated-one", "rotated-two"),
    ] {
        let bearer = refresh_and_commit_openai_tokens(
            jcode_provider_core::CredentialMode::Auto,
            &session.credentials,
            &format!("{old}-refresh"),
            jcode_provider_core::AccountScope::Legacy,
            async move { Ok(response(new)) },
        )
        .await
        .unwrap();
        assert_eq!(bearer, new);
        assert_eq!(token(&session).await, new);
        session.reload_credentials_now();
        assert_eq!(token(&session).await, new);
        session.invalidate_credentials().await;
        assert_eq!(token(&session).await, new);
        session
            .set_credential_mode(OpenAICredentialMode::OAuth)
            .unwrap();
        assert_eq!(token(&session).await, new);
    }
    env.external("external-relogin");
    assert_eq!(token(&session).await, "external-relogin");
}

#[tokio::test]
async fn persisted_rotation_does_not_skip_a_later_rejection_of_its_own_bearer() {
    let _env = TestEnv::new();
    let label = save("work", "old", "work-id");
    let session = provider();
    refresh_and_commit_openai_tokens(
        jcode_provider_core::CredentialMode::Auto,
        &session.credentials,
        "old-refresh",
        jcode_provider_core::AccountScope::Legacy,
        async move {
            rotate(&label, "rotated");
            Ok(response("rotated"))
        },
    )
    .await
    .unwrap();
    assert_eq!(token(&session).await, "rotated");
    let failure: Result<oauth::OAuthTokens> = Err(anyhow::anyhow!(
        "invalid_grant fixture terminal refresh rejection"
    ));
    jcode_base::auth::refresh_state::record_refresh_outcome("openai", "rotated-refresh", &failure);
    let err = force_refresh_openai_token(
        jcode_provider_core::CredentialMode::Auto,
        &session.credentials,
        "rotated-refresh",
        jcode_provider_core::AccountScope::Legacy,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("previously rejected"), "{err:#}");
}

#[tokio::test]
async fn deleted_explicit_oauth_binding_fails_closed_but_api_key_rotation_ignores_it() {
    let _env = TestEnv::new();
    let label = save("work", "old", "work-id");
    let session = provider();
    session.set_oauth_account(Some(&label)).unwrap();
    codex::remove_account(&label).unwrap();
    assert!(
        openai_access_token(
            session.credential_mode_snapshot(),
            session.oauth_account_scope(),
            &session.credentials
        )
        .await
        .is_err()
    );
    let _key = EnvGuard::set("OPENAI_API_KEY", "fixture-platform-one");
    session
        .set_credential_mode(OpenAICredentialMode::ApiKey)
        .unwrap();
    let _rotated = EnvGuard::set("OPENAI_API_KEY", "fixture-platform-two");
    assert_eq!(token(&session).await, "fixture-platform-two");
    let cached = session.credentials.read().await;
    assert!(!OpenAIProvider::is_chatgpt_mode(&cached));
    assert!(cached.account_id.is_none());
    drop(cached);
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let _base = EnvGuard::set("JCODE_OPENAI_API_BASE", format!("http://{address}/v1"));
    let server = tokio::spawn(async move {
        let (mut tcp, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        loop {
            let mut block = [0; 4096];
            let count = tcp.read(&mut block).await.unwrap();
            assert_ne!(count, 0);
            request.extend_from_slice(&block[..count]);
            if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
                let length: usize = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: ")?.parse().ok())
                    .unwrap();
                if request.len() >= end + 4 + length {
                    break;
                }
            }
        }
        let body = "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":1,\"output_tokens\":0}}}\n\n";
        tcp.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
        String::from_utf8(request).unwrap().to_ascii_lowercase()
    });
    let (tx, mut rx) = mpsc::channel(128);
    super::super::openai_stream_runtime::stream_response(
        jcode_provider_core::CredentialMode::Auto,
        Client::new(),
        Arc::clone(&session.credentials),
        jcode_provider_core::AccountScope::Pinned(jcode_provider_core::AccountPin::new(
            label, None,
        )),
        &serde_json::json!({"model":"fixture-api-model","input":[]}),
        "fixture".into(),
        tx,
    )
    .await
    .unwrap();
    while let Some(event) = rx.recv().await {
        event.unwrap();
    }
    let request = server.await.unwrap();
    assert!(request.starts_with("post /v1/responses "));
    assert!(request.contains("authorization: bearer fixture-platform-two\r\n"));
    assert!(!request.contains("chatgpt-account-id:"));
}

#[tokio::test]
async fn external_identity_hydration_keeps_its_rotated_refresh_generation() {
    let env = TestEnv::new();
    env.external("external-old");
    let path = codex::legacy_auth_file_path().unwrap();
    let mut file: Value = jcode_base::storage::read_json(&path).unwrap();
    file["tokens"]["account_id"] = Value::Null;
    jcode_base::storage::write_json_secret(&path, &file).unwrap();
    let session = provider();
    refresh_and_commit_openai_tokens(
        jcode_provider_core::CredentialMode::Auto,
        &session.credentials,
        "external-old-refresh",
        jcode_provider_core::AccountScope::Legacy,
        async { Ok(response("rotated")) },
    )
    .await
    .unwrap();
    file["tokens"]["account_id"] = Value::String("hydrated-workspace".into());
    jcode_base::storage::write_json_secret(&path, &file).unwrap();
    assert_eq!(token(&session).await, "rotated");
    assert_eq!(
        session.credentials.read().await.account_id.as_deref(),
        Some("hydrated-workspace")
    );
    assert_eq!(
        session.credentials.read().await.refresh_token,
        "rotated-refresh"
    );
}

const CAPABILITY_MODEL: &str = "fixture-live-account-model";
fn capability_accounts() -> (OpenAIProvider, String, String) {
    let first = save("cap-first", "first-token", "first-workspace");
    let second = save("cap-second", "second-token", "second-workspace");
    for (scope, tier, effort) in [
        (&first, "ultrafast", "xhigh"),
        (&second, "priority", "medium"),
    ] {
        let mut catalog = jcode_base::provider::OpenAIModelCatalog::default();
        catalog.available_models.push(CAPABILITY_MODEL.into());
        catalog
            .service_tiers
            .insert(CAPABILITY_MODEL.into(), vec![tier.into()]);
        catalog
            .reasoning_efforts
            .insert(CAPABILITY_MODEL.into(), vec![effort.into()]);
        jcode_base::provider::persist_openai_model_catalog_for_scope(scope, &catalog);
    }
    codex::set_active_account(&first).unwrap();
    let session = provider();
    *session.model.try_write().unwrap() = CAPABILITY_MODEL.into();
    session.reload_cached_reasoning_efforts();
    session.set_service_tier("ultrafast").unwrap();
    session.set_reasoning_effort("xhigh").unwrap();
    (session, first, second)
}
fn assert_second_capabilities(session: &OpenAIProvider) {
    assert_eq!(session.service_tier(), None);
    assert_eq!(session.available_efforts(), vec!["medium", "swarm"]);
    assert_eq!(session.reasoning_effort(), None);
    assert!(!session.model_capabilities_need_refresh());
    let request = session.response_request_for_model(CAPABILITY_MODEL, &[], &[], "", true);
    assert!(request.get("service_tier").is_none());
    assert!(
        request
            .get("reasoning")
            .is_none_or(|r| r.get("effort").is_none())
    );
}
#[tokio::test]
async fn direct_account_sync_replaces_tier_and_effort_capabilities_before_request_setup() {
    let _env = TestEnv::new();
    let (session, _, second) = capability_accounts();
    codex::set_active_account(&second).unwrap();
    session.sync_credentials().await.unwrap();
    assert_second_capabilities(&session);
    let uncached = save("uncached", "uncached-token", "uncached-workspace");
    codex::set_active_account(&uncached).unwrap();
    session.sync_credentials().await.unwrap();
    assert!(session.model_capabilities_need_refresh());
    assert!(
        !session
            .model_service_tiers
            .read()
            .unwrap()
            .contains_key(CAPABILITY_MODEL)
    );
}
#[tokio::test]
async fn deferred_account_reload_replaces_tier_and_effort_capabilities_before_publishing_login() {
    let _env = TestEnv::new();
    for follows_saved_default in [false, true] {
        let (session, _, second) = capability_accounts();
        if follows_saved_default {
            session.set_oauth_account(None).unwrap();
        }
        let guard = session.credentials.read().await;
        session.reload_credentials_now();
        tokio::task::yield_now().await;
        if follows_saved_default {
            codex::set_default_account(&second).unwrap();
        } else {
            codex::set_active_account(&second).unwrap();
        }
        drop(guard);
        tokio::time::timeout(Duration::from_secs(2), async {
            while session.credentials.read().await.access_token != "second-token" {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_second_capabilities(&session);
    }
}
#[tokio::test]
async fn capability_sync_keeps_explicit_account_and_platform_catalog_scopes() {
    let _env = TestEnv::new();
    let (session, first, second) = capability_accounts();
    session.set_oauth_account(Some(&first)).unwrap();
    codex::set_active_account(&second).unwrap();
    session.sync_credentials().await.unwrap();
    assert_eq!(session.service_tier().as_deref(), Some("ultrafast"));
    assert_eq!(session.available_efforts(), vec!["xhigh", "swarm"]);
    let _key = EnvGuard::set("OPENAI_API_KEY", "fixture-platform-capabilities");
    let api = codex::load_api_key_credentials().unwrap();
    let scope = OpenAIProvider::catalog_scope_for(&api);
    let mut catalog = jcode_base::provider::OpenAIModelCatalog::default();
    catalog.available_models.push(CAPABILITY_MODEL.into());
    catalog
        .service_tiers
        .insert(CAPABILITY_MODEL.into(), vec!["priority".into()]);
    catalog
        .reasoning_efforts
        .insert(CAPABILITY_MODEL.into(), vec!["medium".into()]);
    jcode_base::provider::persist_openai_model_catalog_for_scope(&scope, &catalog);
    session
        .set_credential_mode(OpenAICredentialMode::ApiKey)
        .unwrap();
    session.sync_credentials().await.unwrap();
    assert_eq!(session.catalog_scope(), scope);
    assert_second_capabilities(&session);
}

#[path = "openai_identity_tests.rs"]
mod identity;

#[tokio::test(flavor = "current_thread")]
async fn complete_reloads_account_capabilities_before_preparing_the_next_request() {
    let _env = TestEnv::new();
    for follows_saved_default in [false, true] {
        let (mut session, _, second) = capability_accounts();
        if follows_saved_default {
            session.set_oauth_account(None).unwrap();
        }
        session.set_transport("https").unwrap();
        session.client = reqwest::Client::builder()
            .proxy(reqwest::Proxy::all("http://127.0.0.1:9").unwrap())
            .build()
            .unwrap();
        if follows_saved_default {
            codex::set_default_account(&second).unwrap();
        } else {
            codex::set_active_account(&second).unwrap();
        }
        let stream = session.complete(&[], &[], "", None).await.unwrap();
        // On this current-thread executor, close the consumer before its transport task can run.
        drop(stream);
        assert_second_capabilities(&session);
        let credentials = session.credentials.try_read().unwrap();
        assert_eq!(credentials.access_token, "second-token");
        assert_eq!(credentials.account_id.as_deref(), Some("second-workspace"));
        drop(credentials);
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn window_default_and_unpin_follow_saved_default_without_moving_legacy_or_pins() {
    use jcode_provider_core::AccountScope;
    let _env = TestEnv::new();
    let first = save("first", "first-token", "first-workspace");
    let second = save("second", "second-token", "second-workspace");
    codex::update_account_profile(&first, Some("first@example.invalid".into())).unwrap();
    codex::update_account_profile(&second, Some("second@example.invalid".into())).unwrap();
    codex::set_active_account(&first).unwrap();
    let legacy = provider();
    let follower = provider();
    follower.set_oauth_account(None).unwrap();
    follower
        .set_credential_mode(OpenAICredentialMode::OAuth)
        .unwrap();
    let pinned = provider();
    pinned.set_oauth_account(Some(&first)).unwrap();
    assert_eq!(token(&follower).await, "first-token");
    assert_eq!(
        follower.active_oauth_account_email().as_deref(),
        Some("first@example.invalid")
    );
    codex::set_default_account(&second).unwrap();
    assert!(follower.active_oauth_account_email().is_none());
    assert!(
        follower.serving_oauth_account_label().is_none(),
        "cached identity must not outlive its default source"
    );
    assert_eq!(codex::get_active_account_override(), Some(first.clone()));
    assert_eq!(token(&legacy).await, "first-token");
    assert_eq!(token(&pinned).await, "first-token");
    assert_eq!(token(&follower).await, "second-token");
    assert_eq!(
        follower.active_oauth_account_email().as_deref(),
        Some("second@example.invalid")
    );
    assert_eq!(
        follower.credentials.read().await.account_id.as_deref(),
        Some("second-workspace")
    );
    assert_eq!(follower.serving_oauth_account_label(), Some(second.clone()));
    assert_eq!(follower.fork().oauth_account_scope(), AccountScope::Default);
    pinned.set_oauth_account(None).unwrap();
    assert_eq!(token(&pinned).await, "second-token");
    codex::remove_account(&first).unwrap();
    // Another process removes the row without clearing this process's override.
    codex::set_active_account_override(Some(first.clone()));
    assert!(
        openai_access_token(
            legacy.credential_mode_snapshot(),
            legacy.oauth_account_scope(),
            &legacy.credentials
        )
        .await
        .is_err()
    );
    assert_eq!(token(&follower).await, "second-token");
    let _key = EnvGuard::set("OPENAI_API_KEY", "fixture-api-key");
    follower
        .set_credential_mode(OpenAICredentialMode::ApiKey)
        .unwrap();
    follower
        .set_account_pin(
            jcode_provider_core::AccountProviderKind::OpenAi,
            Some(jcode_base::auth::account_pins::openai_pin(&second).unwrap()),
        )
        .unwrap();
    assert_eq!(follower.oauth_account_pin().unwrap().label, second);
    assert_eq!(
        follower.credentials.read().await.access_token,
        "fixture-api-key",
        "an API window's retained OAuth pin must not replace its current credential"
    );
    follower.set_oauth_account(None).unwrap();
    assert_eq!(token(&follower).await, "fixture-api-key");
    assert!(follower.credentials.read().await.account_id.is_none());
    assert_eq!(
        follower.credential_mode_snapshot(),
        OpenAICredentialMode::ApiKey
    );
    assert_eq!(
        jcode_env::var("JCODE_RUNTIME_PROVIDER").unwrap(),
        "openai-oauth",
        "a window's billing choice must not change startup preferences"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn default_auto_window_adopts_new_subscription_after_api_only_fork() {
    let _env = TestEnv::new();
    let _key = EnvGuard::set("OPENAI_API_KEY", "fixture-must-not-be-billed");
    let (session, _, second) = capability_accounts();
    session.set_transport("https").unwrap();
    let path = jcode_base::storage::jcode_dir()
        .unwrap()
        .join("openai-auth.json");
    let saved = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    session.set_oauth_account(None).unwrap();
    session
        .set_credential_mode(OpenAICredentialMode::Auto)
        .unwrap();
    let mut api_catalog = jcode_base::provider::OpenAIModelCatalog::default();
    api_catalog.available_models.push(CAPABILITY_MODEL.into());
    api_catalog
        .reasoning_efforts
        .insert(CAPABILITY_MODEL.into(), vec!["low".into()]);
    api_catalog
        .service_tiers
        .insert(CAPABILITY_MODEL.into(), vec!["priority".into()]);
    let scope = session.catalog_scope();
    jcode_base::provider::persist_openai_model_catalog_for_scope(&scope, &api_catalog);
    session.reload_cached_reasoning_efforts();
    let held = session.credentials.write().await;
    assert_eq!(held.access_token, "fixture-must-not-be-billed");
    let fork = session.fork();
    drop(held);
    assert_eq!(
        fork.oauth_account_scope(),
        jcode_provider_core::AccountScope::Default
    );
    std::fs::write(&path, saved).unwrap();
    codex::set_default_account(&second).unwrap();
    let stream = fork.complete(&[], &[], "", None).await.unwrap();
    // Close before the transport task is polled on this current-thread executor.
    drop(stream);
    assert_eq!(
        fork.serving_oauth_account_label().as_deref(),
        Some(second.as_str())
    );
    assert_eq!(fork.available_efforts(), vec!["medium", "swarm"]);
}

#[tokio::test]
async fn old_oauth_refresh_preserves_a_newer_api_key_catalog() {
    let _env = TestEnv::new();
    save("work", "old", "work-id");
    let session = provider();
    session
        .set_credential_mode(OpenAICredentialMode::OAuth)
        .unwrap();
    let oauth_scope = session.catalog_scope();
    let _key = EnvGuard::set("OPENAI_API_KEY", "fixture-new-platform-selection");
    let api = codex::load_api_key_credentials().unwrap();
    let api_scope = OpenAIProvider::catalog_scope_for(&api);
    for (scope, model) in [
        (&oauth_scope, "future-oauth-only"),
        (&api_scope, "future-api-only"),
    ] {
        let mut catalog = jcode_base::provider::OpenAIModelCatalog::default();
        catalog.available_models.push(model.into());
        jcode_base::provider::persist_openai_model_catalog_for_scope(scope, &catalog);
    }
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let cache = Arc::clone(&session.credentials);
    let refresh = tokio::spawn(async move {
        refresh_and_commit_openai_tokens(
            OpenAICredentialMode::OAuth,
            &cache,
            "old-refresh",
            jcode_provider_core::AccountScope::Legacy,
            async move {
                started_tx.send(()).unwrap();
                release_rx.await.unwrap();
                Ok(response("old-rotated"))
            },
        )
        .await
    });
    started_rx.await.unwrap();
    session
        .set_credential_mode(OpenAICredentialMode::ApiKey)
        .unwrap();
    assert!(
        session
            .available_models_for_switching()
            .contains(&"future-api-only".into())
    );
    release_tx.send(()).unwrap();
    refresh.await.unwrap().unwrap();
    assert!(
        session
            .available_models_for_switching()
            .contains(&"future-api-only".into()),
        "stale OAuth refresh replaced the newer API-key catalog"
    );
    assert_eq!(
        session.credentials.read().await.access_token,
        "fixture-new-platform-selection"
    );
    assert_eq!(session.catalog_scope(), api_scope);
}

#[tokio::test]
async fn stale_refresh_rechecks_current_binding_after_a_cache_reload() {
    for scenario in ["removed", "replaced", "switched_removed", "switched", "api"] {
        for refresh_fails in [false, true] {
            let _env = TestEnv::new();
            let label = save("work", "old", "work-id");
            let session = provider();
            session.set_oauth_account(Some(&label)).unwrap();
            session
                .set_credential_mode(OpenAICredentialMode::OAuth)
                .unwrap();
            let pin = session.oauth_account_scope();
            let cache = Arc::clone(&session.credentials);
            let (started_tx, started_rx) = tokio::sync::oneshot::channel();
            let (release_tx, release_rx) = tokio::sync::oneshot::channel();
            let refresh = tokio::spawn(async move {
                refresh_and_commit_openai_tokens(
                    OpenAICredentialMode::OAuth,
                    &cache,
                    "old-refresh",
                    pin,
                    async move {
                        started_tx.send(()).unwrap();
                        release_rx.await.unwrap();
                        if refresh_fails {
                            anyhow::bail!("old refresh rejected");
                        }
                        Ok(response("old-rotated"))
                    },
                )
                .await
            });
            started_rx.await.unwrap();
            rotate(&label, "new");
            session.reload_credentials_now();
            assert_eq!(session.credentials.read().await.access_token, "new");
            let _key = (scenario == "api")
                .then(|| EnvGuard::set("OPENAI_API_KEY", "fixture-new-platform-selection"));
            match scenario {
                "removed" => {
                    codex::remove_account(&label).unwrap();
                }
                "replaced" => {
                    codex::remove_account(&label).unwrap();
                    save(&label, "replacement", "replacement-id");
                }
                "switched" | "switched_removed" => {
                    let second = save("second", "second", "second-id");
                    session.set_oauth_account(Some(&second)).unwrap();
                    if scenario == "switched_removed" {
                        codex::remove_account(&second).unwrap();
                    }
                }
                "api" => {
                    session
                        .set_credential_mode(OpenAICredentialMode::ApiKey)
                        .unwrap();
                    codex::remove_account(&label).unwrap();
                }
                _ => unreachable!(),
            }
            release_tx.send(()).unwrap();
            let result = refresh.await.unwrap();
            match scenario {
                "switched" => assert_eq!(result.unwrap(), "second"),
                "api" => assert_eq!(result.unwrap(), "fixture-new-platform-selection"),
                _ => assert!(
                    result.is_err(),
                    "stale refresh reused a removed or replaced account: {scenario}/{refresh_fails}"
                ),
            }
        }
    }
}

#[tokio::test]
async fn stale_refresh_before_entry_rechecks_a_removed_binding() {
    let _env = TestEnv::new();
    let label = save("work", "old", "work-id");
    let session = provider();
    session.set_oauth_account(Some(&label)).unwrap();
    let pin = session.oauth_account_scope();
    rotate(&label, "new");
    session.reload_credentials_now();
    codex::remove_account(&label).unwrap();
    let result = refresh_and_commit_openai_tokens(
        OpenAICredentialMode::OAuth,
        &session.credentials,
        "old-refresh",
        pin,
        async { panic!("a stale refresh must not start another rotation") },
    )
    .await;
    assert!(result.is_err(), "stale entry reused a removed account");
}

#[tokio::test]
async fn restored_retained_pin_keeps_api_billing_and_rejects_reused_label_on_oauth() {
    for same_workspace in [false, true] {
        let _env = TestEnv::new();
        let _key = EnvGuard::set("OPENAI_API_KEY", "fixture-retained-api");
        let label = save("retained", "original-retained", "original-workspace");
        let pin = jcode_base::auth::account_pins::openai_pin(&label).unwrap();
        let session = provider();
        session.set_oauth_account(None).unwrap();
        session
            .set_credential_mode(OpenAICredentialMode::ApiKey)
            .unwrap();
        assert_eq!(token(&session).await, "fixture-retained-api");
        codex::remove_account(&label).unwrap();
        let replacement_workspace = if same_workspace {
            "original-workspace"
        } else {
            "reused-workspace"
        };
        save(&label, "reused-retained", replacement_workspace);
        session
            .restore_account_pin(jcode_provider_core::AccountProviderKind::OpenAi, &pin)
            .unwrap();
        assert_eq!(session.oauth_account_pin(), Some(pin.clone()));
        assert_eq!(session.fork().oauth_account_pin(), Some(pin));
        assert_eq!(
            session.credentials.read().await.access_token,
            "fixture-retained-api"
        );
        assert_eq!(token(&session).await, "fixture-retained-api");
        let selection = session.set_credential_mode(OpenAICredentialMode::OAuth);
        assert!(selection.is_err());
        assert_eq!(
            session.credential_mode_snapshot(),
            OpenAICredentialMode::ApiKey
        );
        assert_eq!(token(&session).await, "fixture-retained-api");
        session.set_oauth_account(Some(&label)).unwrap();
        session
            .set_credential_mode(OpenAICredentialMode::OAuth)
            .unwrap();
        assert_eq!(token(&session).await, "reused-retained");
        assert_eq!(
            session.credentials.read().await.account_id.as_deref(),
            Some(replacement_workspace)
        );
    }
}

#[tokio::test]
async fn default_refresh_coordinator_uses_the_selected_subscription_not_legacy_override() {
    let _env = TestEnv::new();
    let first = save("first", "legacy-refreshed", "legacy-workspace");
    let second = save("second", "default-refreshed", "default-workspace");
    codex::set_active_account(&first).unwrap();
    codex::set_default_account(&second).unwrap();
    let source = codex::load_default_oauth_credentials().unwrap();
    let tokens = refresh_scoped_openai_tokens(
        &jcode_provider_core::AccountScope::Default,
        &source,
        "previous-default-refresh",
    )
    .await
    .unwrap();
    assert_eq!(tokens.access_token, "default-refreshed");
    assert_eq!(tokens.refresh_token, "default-refreshed-refresh");
    assert_eq!(codex::get_active_account_override(), Some(first));
    // An unpinned session still follows the override. Its refresh is bound by
    // the token it holds, never by whichever account happens to be active.
    let legacy = super::super::account_binding::load_for_scope(
        OpenAICredentialMode::OAuth,
        &jcode_provider_core::AccountScope::Legacy,
    )
    .unwrap();
    assert_eq!(legacy.access_token, "legacy-refreshed");
}
