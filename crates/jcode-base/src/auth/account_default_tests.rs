use super::*;

pub(crate) struct Home {
    _home: super::tests::TestHome,
    env: Vec<(&'static str, Option<std::ffi::OsString>)>,
    claude_override: Option<String>,
    openai_override: Option<String>,
}
impl Home {
    pub(crate) fn new() -> Self {
        let home = super::tests::TestHome::new();
        let keys = ["CLAUDE_CODE_OAUTH_TOKEN", "OPENAI_API_KEY"];
        let env = keys
            .into_iter()
            .map(|key| (key, jcode_env::var_os(key)))
            .collect();
        for key in keys {
            crate::env::remove_var(key);
        }
        let claude_override = claude::get_active_account_override();
        let openai_override = codex::get_active_account_override();
        claude::set_active_account_override(None);
        codex::set_active_account_override(None);
        crate::config::Config::invalidate_cache();
        Self {
            _home: home,
            env,
            claude_override,
            openai_override,
        }
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        for (key, value) in self.env.drain(..) {
            match value {
                Some(value) => crate::env::set_var(key, value),
                None => crate::env::remove_var(key),
            }
        }
        claude::set_active_account_override(self.claude_override.take());
        codex::set_active_account_override(self.openai_override.take());
        crate::config::Config::invalidate_cache();
    }
}

fn claude_account(name: &str) -> String {
    claude::upsert_account(claude::AnthropicAccount {
        record_id: None,
        label: name.into(),
        access: format!("access-{name}"),
        refresh: format!("refresh-{name}"),
        expires: i64::MAX,
        email: Some(format!("{name}@example.invalid")),
        subscription_type: Some("max".into()),
        scopes: Vec::new(),
    })
    .unwrap()
}

#[test]
fn stored_defaults_preserve_existing_runtime_choices_and_every_login_record() {
    let _home = Home::new();
    let a = claude_account("first");
    let b = claude_account("second");
    let x = super::tests::openai_account("first", "first-workspace");
    let y = super::tests::openai_account("second", "second-workspace");
    claude::set_active_account(&a).unwrap();
    codex::set_active_account(&x).unwrap();
    let claude_records = serde_json::to_value(claude::list_accounts().unwrap()).unwrap();
    let openai_records = serde_json::to_value(codex::list_accounts().unwrap()).unwrap();
    let legacy_claude = claude::load_credentials().unwrap().access_token;
    let legacy_openai = codex::load_oauth_credentials().unwrap().access_token;
    claude::set_default_account(&b).unwrap();
    codex::set_default_account(&y).unwrap();
    assert_eq!(
        claude::default_account_label().unwrap().as_deref(),
        Some(b.as_str())
    );
    assert_eq!(
        codex::default_account_label().unwrap().as_deref(),
        Some(y.as_str())
    );
    assert_eq!(
        claude::get_active_account_override().as_deref(),
        Some(a.as_str())
    );
    assert_eq!(
        codex::get_active_account_override().as_deref(),
        Some(x.as_str())
    );
    assert_eq!(
        claude::load_credentials().unwrap().access_token,
        legacy_claude
    );
    assert_eq!(
        codex::load_oauth_credentials().unwrap().access_token,
        legacy_openai
    );
    assert_eq!(
        claude::load_default_credentials().unwrap().access_token,
        claude::load_credentials_for_account(&b)
            .unwrap()
            .access_token
    );
    assert_eq!(
        codex::load_default_oauth_credentials()
            .unwrap()
            .access_token,
        codex::load_credentials_for_account(&y)
            .unwrap()
            .access_token
    );
    assert_eq!(
        serde_json::to_value(claude::list_accounts().unwrap()).unwrap(),
        claude_records
    );
    assert_eq!(
        serde_json::to_value(codex::list_accounts().unwrap()).unwrap(),
        openai_records
    );
}

#[test]
fn rejected_default_changes_preserve_store_bytes_and_current_selection() {
    let _home = Home::new();
    let a = claude_account("only");
    let b = super::tests::openai_account("only", "only-workspace");
    claude::set_active_account(&a).unwrap();
    codex::set_active_account(&b).unwrap();
    let root = crate::storage::jcode_dir().unwrap();
    let claude_before = std::fs::read(root.join("auth.json")).unwrap();
    let openai_before = std::fs::read(root.join("openai-auth.json")).unwrap();
    assert!(claude::set_default_account("missing").is_err());
    assert!(codex::set_default_account("missing").is_err());
    assert_eq!(
        std::fs::read(root.join("auth.json")).unwrap(),
        claude_before
    );
    assert_eq!(
        std::fs::read(root.join("openai-auth.json")).unwrap(),
        openai_before
    );
    assert_eq!(
        claude::get_active_account_override().as_deref(),
        Some(a.as_str())
    );
    assert_eq!(
        codex::get_active_account_override().as_deref(),
        Some(b.as_str())
    );
}

#[test]
fn default_oauth_loading_never_returns_an_available_api_key() {
    let _home = Home::new();
    crate::env::set_var("OPENAI_API_KEY", "fixture-default-api-key");
    assert!(codex::load_default_oauth_credentials().is_err());
    assert_eq!(
        codex::load_default_credentials().unwrap().access_token,
        "fixture-default-api-key"
    );
    assert_eq!(
        codex::load_api_key_credentials().unwrap().access_token,
        "fixture-default-api-key"
    );
}

#[test]
fn shared_default_loading_preserves_explicit_native_consent_and_precedence() {
    let _home = Home::new();
    let label = claude_account("saved-default");
    let saved = claude::load_credentials_for_account(&label)
        .unwrap()
        .access_token;
    crate::env::set_var(
        "CLAUDE_CODE_OAUTH_TOKEN",
        serde_json::json!({
            "accessToken": "fixture-explicit-native-default",
            "expiresAt": i64::MAX,
            "scopes": ["user:inference"]
        })
        .to_string(),
    );
    assert_eq!(
        claude::load_default_credentials().unwrap().access_token,
        saved
    );
    crate::config::Config::allow_external_auth_source(claude::CLAUDE_CODE_NATIVE_AUTH_SOURCE_ID)
        .unwrap();
    assert_eq!(
        claude::load_default_credentials().unwrap().access_token,
        "fixture-explicit-native-default"
    );
    assert_eq!(
        claude::load_credentials().unwrap().access_token,
        "fixture-explicit-native-default"
    );
}

#[test]
fn saved_default_setting_preserves_windows_and_another_familys_default_route() {
    use jcode_provider_core::AccountProviderKind;
    let _home = Home::new();
    let a = claude_account("first");
    let b = claude_account("second");
    let x = super::tests::openai_account("first", "first-workspace");
    let y = super::tests::openai_account("second", "second-workspace");
    claude::set_active_account(&a).unwrap();
    codex::set_active_account(&x).unwrap();
    crate::config::Config::set_default_provider(Some("claude-oauth")).unwrap();
    let mut pool = super::super::account_pool::AccountPool::default();
    pool.members = vec![
        format!("claude:{a}"),
        format!("claude:{b}"),
        format!("openai:{x}"),
        format!("openai:{y}"),
    ];
    pool.save().unwrap();
    let original = pool.clone();
    set_default_saved_account(AccountProviderKind::OpenAi, &y).unwrap();
    assert_eq!(
        super::super::account_pool::AccountPool::load(),
        original,
        "another provider's saved default cannot move the configured default route"
    );
    set_default_saved_account(AccountProviderKind::Claude, &b).unwrap();
    assert_eq!(
        super::super::account_pool::AccountPool::load().members[0],
        format!("claude:{b}")
    );
    assert_eq!(claude::get_active_account_override(), Some(a));
    assert_eq!(codex::get_active_account_override(), Some(x));
    assert_eq!(claude::default_account_label().unwrap(), Some(b));
    assert_eq!(codex::default_account_label().unwrap(), Some(y));
    assert_eq!(
        crate::config::Config::load()
            .provider
            .default_provider
            .as_deref(),
        Some("claude-oauth")
    );
}
