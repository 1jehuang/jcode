use super::*;

pub(super) struct Home {
    _dir: tempfile::TempDir,
    previous: Vec<(&'static str, Option<std::ffi::OsString>)>,
    previous_account: Option<String>,
}
impl Home {
    pub(super) fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let keys = [
            "JCODE_HOME",
            "JCODE_GLOBAL_HOME",
            "ANTHROPIC_AUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDE_CONFIG_DIR",
        ];
        let previous = keys
            .into_iter()
            .map(|key| (key, jcode_env::var_os(key)))
            .collect();
        for key in keys {
            crate::env::remove_var(key);
        }
        crate::env::set_var("JCODE_HOME", dir.path());
        crate::env::set_var("JCODE_GLOBAL_HOME", dir.path().join("global"));
        crate::env::set_var("CLAUDE_CONFIG_DIR", dir.path().join("claude"));
        let previous_account = auth::claude::get_active_account_override();
        auth::claude::set_active_account_override(None);
        crate::config::Config::invalidate_cache();
        Self {
            _dir: dir,
            previous,
            previous_account,
        }
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        for (key, value) in self.previous.drain(..) {
            match value {
                Some(value) => crate::env::set_var(key, value),
                None => crate::env::remove_var(key),
            }
        }
        auth::claude::set_active_account_override(self.previous_account.take());
        crate::config::Config::invalidate_cache();
        crate::auth::AuthStatus::invalidate_cache();
    }
}

pub(super) fn account(label: &str, token: &str) -> auth::claude::AnthropicAccount {
    auth::claude::AnthropicAccount {
        record_id: None,
        label: label.into(),
        access: token.into(),
        refresh: format!("refresh-{token}"),
        expires: i64::MAX,
        email: None,
        subscription_type: None,
        scopes: Vec::new(),
    }
}
pub(super) fn quota() -> UsageData {
    UsageData {
        five_hour: 1.0,
        seven_day: 1.0,
        five_hour_resets_at: Some((chrono::Utc::now() + chrono::Duration::hours(2)).to_rfc3339()),
        seven_day_resets_at: Some((chrono::Utc::now() + chrono::Duration::days(2)).to_rfc3339()),
        fetched_at: Some(Instant::now()),
        last_success_at: Some(Instant::now()),
        ..Default::default()
    }
}

#[test]
fn replaced_claude_login_cannot_inherit_or_receive_old_credentials_quota() {
    let _guard = crate::storage::lock_test_env();
    let _home = Home::new();
    let label = auth::claude::upsert_account(account("claude-otter", "old-quota-fixture")).unwrap();
    let old_key = anthropic_usage_cache_key("old-quota-fixture", Some(&label));
    store_anthropic_usage(old_key.clone(), quota());
    let provider = MultiAccountProviderKind::Anthropic;
    assert!(account_known_exhausted(provider, &label));
    let mut auth = auth::claude::load_auth_file().unwrap();
    auth.anthropic_accounts[0].access = "replacement-quota-fixture".into();
    auth.anthropic_accounts[0].refresh = "replacement-refresh-fixture".into();
    auth::claude::save_auth_file(&auth).unwrap();
    assert!(
        !account_known_exhausted(provider, &label),
        "replacement must not inherit exhausted quota"
    );
    assert!(cached_account_usage_status_snapshot(provider, &label).is_none());
    let new_key = anthropic_usage_cache_key("replacement-quota-fixture", Some(&label));
    assert_ne!(old_key, new_key);
    store_anthropic_usage(old_key.clone(), quota());
    assert!(
        !account_known_exhausted(provider, &label),
        "late old response must stay with its credential"
    );
    store_anthropic_usage(
        new_key.clone(),
        UsageData {
            five_hour: 0.1,
            seven_day: 0.2,
            ..quota()
        },
    );
    assert_eq!(
        cached_account_usage_snapshot(provider, &label)
            .unwrap()
            .five_hour_ratio,
        Some(0.1)
    );
    let mut cache = anthropic_usage_cache().lock().unwrap();
    cache.remove(&old_key);
    cache.remove(&new_key);
}

#[test]
fn enqueue_requires_a_stable_login_even_when_selection_switches_back() {
    let _guard = crate::storage::lock_test_env();
    let _home = Home::new();
    let a = auth::claude::upsert_account(account("claude-otter", "enqueue-a-fixture")).unwrap();
    let b = auth::claude::upsert_account(account("claude-fox", "enqueue-b-fixture")).unwrap();
    auth::claude::set_active_account(&a).unwrap();
    let expected = accessors::current_anthropic_usage_key();
    let (total, key) = enqueue_with_stable_anthropic_key(|| 3);
    assert_eq!(total, 3);
    assert_eq!(key, expected);
    let (_, key) = enqueue_with_stable_anthropic_key(|| {
        auth::claude::set_active_account(&b).unwrap();
        auth::claude::set_active_account(&a).unwrap();
        2
    });
    assert!(
        key.is_none(),
        "an intervening selection invalidates the enqueue snapshot"
    );
}

#[test]
#[ignore = "private subprocess of cross_process_replacement_discards_active_and_persisted_quota"]
fn usage_credential_replacement_process() {
    assert_eq!(
        jcode_env::var("JCODE_TEST_USAGE_REPLACEMENT").as_deref(),
        Ok("1")
    );
    let mut auth = auth::claude::load_auth_file().unwrap();
    assert_eq!(auth.anthropic_accounts.len(), 1);
    auth.anthropic_accounts[0].access = "cross-process-new-usage".into();
    auth.anthropic_accounts[0].refresh = "cross-process-new-refresh".into();
    auth::claude::save_auth_file(&auth).unwrap();
}
