use super::super::credential_cache_tests::{Home, account, quota};
use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}
fn seed(token_a: &str, token_b: &str) -> (String, String) {
    let a = auth::claude::upsert_account(account("claude-otter", token_a)).unwrap();
    let b = auth::claude::upsert_account(account("claude-fox", token_b)).unwrap();
    auth::claude::set_active_account(&a).unwrap();
    (a, b)
}

#[test]
fn actual_inflight_usage_success_and_failure_cannot_replace_the_new_login() {
    let _guard = crate::storage::lock_test_env();
    let _home = Home::new();
    runtime().block_on(async {
        for status in [200, 401] {
            let token_a = format!("inflight-quota-a-{status}");
            let token_b = format!("inflight-quota-b-{status}");
            let (_, b) = seed(&token_a, &token_b);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/usage", listener.local_addr().unwrap());
            let (started_tx, started_rx) = tokio::sync::oneshot::channel();
            let (release_tx, release_rx) = tokio::sync::oneshot::channel();
            let expected_a = token_a.clone(); let expected_b = token_b.clone();
            let server = tokio::spawn(async move {
                let (mut old, _) = listener.accept().await.unwrap();
                let mut bytes = [0;8192];
                let read = old.read(&mut bytes).await.unwrap();
                assert!(String::from_utf8_lossy(&bytes[..read]).contains(&format!("Bearer {expected_a}")));
                started_tx.send(()).unwrap();
                let old_response = tokio::spawn(async move {
                    release_rx.await.unwrap();
                    let body = r#"{"five_hour":{"utilization":100},"seven_day":{"utilization":100}}"#;
                    old.write_all(format!("HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
                });
                let (mut fresh, _) = listener.accept().await.unwrap();
                let read = fresh.read(&mut bytes).await.unwrap();
                assert!(String::from_utf8_lossy(&bytes[..read]).contains(&format!("Bearer {expected_b}")));
                let body = r#"{"five_hour":{"utilization":10},"seven_day":{"utilization":20}}"#;
                fresh.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
                old_response.await.unwrap();
            });
            let cell = get_usage().await;
            let old_cell = cell.clone(); let old_url = url.clone();
            let old = tokio::spawn(async move {refresh_usage(old_cell, &old_url).await;});
            tokio::time::timeout(Duration::from_secs(3),started_rx).await.unwrap().unwrap();
            auth::claude::set_active_account(&b).unwrap();
            refresh_usage(cell.clone(), &url).await;
            let expected_key = anthropic_usage_cache_key(&token_b, Some(&b));
            assert_eq!(cell.read().await.key.as_deref(),Some(expected_key.as_str()));
            assert_eq!(cell.read().await.data.seven_day,0.2);
            release_tx.send(()).unwrap();
            old.await.unwrap(); server.await.unwrap();
            let current = cell.read().await;
            assert_eq!(current.key.as_deref(),Some(expected_key.as_str()));
            assert_eq!(current.data.seven_day,0.2);
            assert!(current.data.last_error.is_none());
            assert!(!active_claude_usage_exhausted_sync());
        }
    });
}

#[test]
fn aggregate_reports_cannot_clear_scoped_failure_or_cross_a_login_generation() {
    let _guard = crate::storage::lock_test_env();
    let _home = Home::new();
    let (a, b) = seed("aggregate-a-fixture", "aggregate-b-fixture");
    runtime().block_on(async {
        let key = current_anthropic_usage_key().unwrap();
        let generation = credential_keys::anthropic_usage_generation();
        let failure = UsageData {
            last_error: Some("Usage API error (429)".into()),
            ..quota()
        };
        store_anthropic_usage(key.clone(), failure);
        let reports = [ProviderUsage {
            provider_name: "Anthropic API key".into(),
            limits: vec![super::super::UsageLimit {
                name: "5-hour window".into(),
                usage_percent: 0.0,
                resets_at: None,
            }],
            ..Default::default()
        }];
        super::super::sync_cached_usage_from_reports(
            &reports,
            Some(&key),
            generation,
            openai_usage_generation(),
        )
        .await;
        let cell = get_usage().await;
        assert_eq!(
            cell.read().await.data.last_error.as_deref(),
            Some("Usage API error (429)")
        );
        auth::claude::set_active_account(&b).unwrap();
        let new_key = current_anthropic_usage_key().unwrap();
        let healthy = UsageData {
            five_hour: 0.1,
            seven_day: 0.2,
            ..quota()
        };
        store_anthropic_usage(new_key.clone(), healthy.clone());
        *cell.write().await = ActiveUsage {
            key: Some(new_key.clone()),
            data: healthy,
        };
        super::super::sync_cached_usage_from_reports(
            &reports,
            Some(&key),
            generation,
            openai_usage_generation(),
        )
        .await;
        assert_eq!(cell.read().await.key.as_deref(), Some(new_key.as_str()));
        assert_eq!(cell.read().await.data.seven_day, 0.2);
        assert_ne!(a, b);
    });
}

#[test]
fn dropping_an_unpolled_usage_refresh_releases_admission() {
    let _guard = crate::storage::lock_test_env();
    let _home = Home::new();
    let runtime = runtime();
    runtime.block_on(async {
        let cell = get_usage().await;
        try_spawn_refresh(cell);
        assert!(REFRESH_IN_FLIGHT.load(Ordering::SeqCst));
    });
    drop(runtime);
    assert!(!REFRESH_IN_FLIGHT.load(Ordering::SeqCst));
    assert!(std::panic::catch_unwind(get_sync).is_ok());
}

#[test]
fn approved_external_credential_usage_is_not_hidden_by_saved_account_selection() {
    let _guard = crate::storage::lock_test_env();
    let _home = Home::new();
    seed("saved-quota-a", "saved-quota-b");
    let path = std::path::PathBuf::from(std::env::var_os("CLAUDE_CONFIG_DIR").unwrap())
        .join(".credentials.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    crate::storage::write_json_secret(
        &path,
        &serde_json::json!({"claudeAiOauth": {
            "accessToken": "approved-external-quota",
            "refreshToken": "approved-external-refresh",
            "expiresAt": i64::MAX
        }}),
    )
    .unwrap();
    crate::config::Config::allow_external_auth_source_for_path(
        auth::claude::CLAUDE_CODE_AUTH_SOURCE_ID,
        &path,
    )
    .unwrap();
    runtime().block_on(async {
        let key = current_anthropic_usage_key().unwrap();
        assert_eq!(
            key,
            anthropic_usage_cache_key("approved-external-quota", None)
        );
        let cell = get_usage().await;
        *cell.write().await = ActiveUsage {
            key: Some(key),
            data: quota(),
        };
        assert_eq!(
            get_sync().seven_day,
            1.0,
            "usage belongs to the selected external credential"
        );
        assert!(active_claude_usage_exhausted_sync());
        for saved in auth::claude::list_accounts().unwrap() {
            store_anthropic_usage(
                anthropic_usage_cache_key(&saved.access, None),
                UsageData {
                    five_hour: 0.1,
                    seven_day: 0.2,
                    ..quota()
                },
            );
        }
        let report = anthropic_account_usage_probe_sync().unwrap();
        assert!(
            report
                .accounts
                .iter()
                .all(|saved| saved.five_hour_ratio == Some(0.1)),
            "saved-account probes must not borrow the selected external credential's quota"
        );
    });
}

#[test]
fn cross_process_replacement_discards_active_and_persisted_quota() {
    let _guard = crate::storage::lock_test_env();
    let _home = Home::new();
    let label =
        auth::claude::upsert_account(account("claude-otter", "cross-process-old-usage")).unwrap();
    runtime().block_on(async {
        let key = current_anthropic_usage_key().unwrap();
        let data = super::super::disk_cache::store_success(&key, &quota());
        store_anthropic_usage(key.clone(), data.clone());
        let cell = get_usage().await;
        *cell.write().await = ActiveUsage {
            key: Some(key.clone()),
            data,
        };
        assert!(active_claude_usage_exhausted_sync());
        struct Child(std::process::Child);
        impl Drop for Child {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let mut child = Child(
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "usage::credential_cache_tests::usage_credential_replacement_process",
                    "--ignored",
                    "--nocapture",
                ])
                .env("JCODE_TEST_USAGE_REPLACEMENT", "1")
                .spawn()
                .unwrap(),
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            assert!(Instant::now() < deadline, "credential writer must finish");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !active_claude_usage_exhausted_sync(),
            "actual request precheck must reread the replacement credential"
        );
        assert_eq!(get_sync().seven_day, 0.0);
        assert!(!account_known_exhausted(
            MultiAccountProviderKind::Anthropic,
            &label
        ));
        anthropic_usage_cache().lock().unwrap().remove(&key);
        super::super::cache::hydrate_persisted_account_usage();
        assert!(
            !account_known_exhausted(MultiAccountProviderKind::Anthropic, &label),
            "cold routing must not import the old credential's disk quota"
        );
    });
}

#[test]
fn aggregate_publication_rechecks_identity_after_waiting_for_the_active_cache() {
    let _guard = crate::storage::lock_test_env();
    let _home = Home::new();
    let (_, b) = seed("deferred-usage-a", "deferred-usage-b");
    runtime().block_on(async {
        let key = current_anthropic_usage_key().unwrap();
        let generation = credential_keys::anthropic_usage_generation();
        store_anthropic_usage(key.clone(), quota());
        let cell = get_usage().await;
        let mut held = cell.write().await;
        let waiting = tokio::spawn(async move {
            super::super::sync_active_anthropic_usage_from_reports(Some(&key), generation).await;
        });
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished());
        auth::claude::set_active_account(&b).unwrap();
        let key_b = current_anthropic_usage_key().unwrap();
        *held = ActiveUsage {
            key: Some(key_b.clone()),
            data: UsageData {
                five_hour: 0.1,
                seven_day: 0.2,
                ..quota()
            },
        };
        drop(held);
        waiting.await.unwrap();
        assert_eq!(cell.read().await.key.as_deref(), Some(key_b.as_str()));
        assert_eq!(get_sync().seven_day, 0.2);
    });
}

#[test]
fn actual_usage_refresh_follows_its_credential_instead_of_the_saved_default() {
    let _guard = crate::storage::lock_test_env();
    let _home = Home::new();
    runtime().block_on(async {
        let (default, source) = seed("usage-refresh-default-control", "usage-refresh-source-control");
        let mut credentials = auth::claude::load_credentials_for_account(&source).unwrap();
        let refresh_source = auth::claude::ClaudeRefreshSource::Account(
            auth::account_pins::claude_pin(&source).unwrap(),
        );
        auth::claude::update_account_tokens(&source, &credentials.access_token, "usage-refreshed-source-refresh", i64::MAX).unwrap();
        credentials.expires_at = chrono::Utc::now().timestamp_millis()+120_000;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/usage", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = [0; 8192];
            let size = socket.read(&mut bytes).await.unwrap();
            let request = String::from_utf8_lossy(&bytes[..size]).to_string();
            let body = r#"{"five_hour":{"utilization":10},"seven_day":{"utilization":20}}"#;
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            request
        });
        let (_, usage) = fetch_usage(credentials, refresh_source, Some(default.clone()), &url).await;
        assert_eq!(usage.unwrap().seven_day, 0.2);
        let request = server.await.unwrap();
        assert!(request.contains("Bearer usage-refresh-source-control"), "usage request borrowed the saved default's bearer");
        assert_eq!(auth::claude::default_account_label().unwrap(), Some(default));
    });
}
