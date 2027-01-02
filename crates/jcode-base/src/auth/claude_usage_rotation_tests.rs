use super::*;

fn cache_quota(token: &str, label: &str, five: &str, seven: &str) {
    let mut headers = reqwest::header::HeaderMap::new();
    let reset = (chrono::Utc::now() + chrono::Duration::days(3))
        .timestamp()
        .to_string();
    for (window, ratio) in [("5h", five), ("7d", seven)] {
        headers.insert(
            reqwest::header::HeaderName::from_bytes(
                format!("anthropic-ratelimit-unified-{window}-utilization").as_bytes(),
            )
            .unwrap(),
            ratio.parse().unwrap(),
        );
        headers.insert(
            reqwest::header::HeaderName::from_bytes(
                format!("anthropic-ratelimit-unified-{window}-reset").as_bytes(),
            )
            .unwrap(),
            reset.parse().unwrap(),
        );
    }
    crate::usage::record_anthropic_response_limits(token, Some(label), &headers);
}

#[tokio::test]
async fn aggregate_keeps_rotated_and_unrelated_claude_reports_after_verified_refresh() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let _global = EnvGuard::set(
        "JCODE_GLOBAL_HOME",
        Some(_sandbox.root().join("global").as_os_str()),
    );
    let _native = EnvGuard::set("CLAUDE_CODE_OAUTH_TOKEN", None);
    let _config = EnvGuard::set(
        "CLAUDE_CONFIG_DIR",
        Some(_sandbox.root().join("claude").as_os_str()),
    );
    let prior = claude::get_active_account_override();
    claude::set_active_account_override(None);
    struct Restore(Option<String>);
    impl Drop for Restore {
        fn drop(&mut self) {
            claude::set_active_account_override(self.0.take());
        }
    }
    let _restore = Restore(prior);
    let mut auth = JcodeAuthFile::default();
    for (label, token) in [
        ("claude-otter", "aggregate-rotation-a"),
        ("claude-fox", "aggregate-rotation-b"),
    ] {
        let mut row = login(label, &format!("{token}-refresh"));
        row.access = token.into();
        row.email = Some(format!("{label}@example.invalid"));
        row.expires = i64::MAX;
        auth.anthropic_accounts.push(row);
    }
    auth.active_anthropic_account = Some("claude-otter".into());
    claude::save_auth_file(&auth).unwrap();
    cache_quota("aggregate-rotation-a", "claude-otter", "0.125", "0.25");
    cache_quota("aggregate-rotation-b", "claude-fox", "0.5", "0.75");
    let mut rotated = false;
    let mut progress = Vec::new();
    let reports = crate::usage::fetch_all_provider_usage_progressive(|update| {
        if !rotated && update.completed == 1 && !update.done {
            let expected = claude_auth::capture_refresh_account(
                "claude-otter",
                "aggregate-rotation-a-refresh",
            )
            .unwrap();
            let tokens = OAuthTokens {
                access_token: "aggregate-rotated-a".into(),
                refresh_token: "aggregate-rotated-refresh-a".into(),
                expires_at: i64::MAX,
                id_token: None,
                scopes: vec![],
            };
            claude_auth::commit_captured_refresh(
                "claude-otter",
                expected.as_ref(),
                "aggregate-rotation-a-refresh",
                &tokens,
            )
            .unwrap();
            rotated = true;
        }
        progress.push(update);
    })
    .await;
    assert!(
        rotated,
        "verified production CAS must run during collection"
    );
    assert_eq!(
        reports.len(),
        2,
        "rotation must preserve both saved account reports"
    );
    for (label, ratios) in [("claude-otter", [12.5, 25.0]), ("claude-fox", [50.0, 75.0])] {
        let report = reports
            .iter()
            .find(|r| {
                let email = format!("{label}@example.invalid");
                r.provider_name
                    .contains(&crate::auth::account_store::mask_email(&email))
            })
            .unwrap();
        assert!(report.error.is_none());
        assert_eq!(
            report
                .limits
                .iter()
                .map(|limit| limit.usage_percent)
                .collect::<Vec<_>>(),
            ratios
        );
    }
    assert!(progress.last().unwrap().done);
    assert_eq!(
        progress.last().unwrap().completed,
        progress.last().unwrap().total
    );
    assert_eq!(progress.last().unwrap().results.len(), 2);
    let cached = crate::usage::fetch_all_provider_usage().await;
    assert_eq!(
        cached.len(),
        2,
        "stable retry must publish the complete aggregate cache"
    );
    assert_eq!(
        claude::list_accounts().unwrap()[0].access,
        "aggregate-rotated-a"
    );
}

#[tokio::test]
async fn aggregate_replacement_recollects_current_quota_and_bounds_repeated_churn() {
    let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let _global = EnvGuard::set(
        "JCODE_GLOBAL_HOME",
        Some(_sandbox.root().join("global").as_os_str()),
    );
    let _native = EnvGuard::set("CLAUDE_CODE_OAUTH_TOKEN", None);
    let _config = EnvGuard::set(
        "CLAUDE_CONFIG_DIR",
        Some(_sandbox.root().join("claude").as_os_str()),
    );
    for continuous in [false, true] {
        let mut auth = JcodeAuthFile::default();
        let mut row = login("claude-otter", "replacement-source-refresh");
        row.access = format!("replacement-source-{continuous}");
        row.expires = i64::MAX;
        cache_quota(&row.access, &row.label, "1", "1");
        auth.anthropic_accounts.push(row);
        auth.active_anthropic_account = Some("claude-otter".into());
        claude::save_auth_file(&auth).unwrap();
        let mut changes = 0;
        let mut done = None;
        let reports = crate::usage::fetch_all_provider_usage_progressive(|update| {
            if !update.done && update.completed > 0 && (continuous || changes == 0) {
                changes += 1;
                let mut auth = claude::load_auth_file().unwrap();
                let row = &mut auth.anthropic_accounts[0];
                row.access = format!("replacement-current-{continuous}-{changes}");
                row.refresh = format!("replacement-current-refresh-{changes}");
                cache_quota(&row.access, &row.label, "0.125", "0.25");
                claude::save_auth_file(&auth).unwrap();
            }
            if update.done {
                done = Some(update);
            }
        })
        .await;
        assert_eq!(reports.len(), 1);
        if continuous {
            assert_eq!(changes, 2, "continuous login changes must not loop forever");
            assert!(
                reports[0]
                    .error
                    .as_deref()
                    .unwrap()
                    .contains("changed again")
            );
            assert!(
                reports[0].limits.is_empty(),
                "superseded quotas must not appear current"
            );
        } else {
            assert_eq!(changes, 1);
            assert!(reports[0].error.is_none());
            assert_eq!(
                reports[0]
                    .limits
                    .iter()
                    .map(|limit| limit.usage_percent)
                    .collect::<Vec<_>>(),
                [12.5, 25.0]
            );
        }
        let done = done.unwrap();
        assert_eq!(done.completed, done.total);
    }
}
