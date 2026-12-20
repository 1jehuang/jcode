#[test]
fn first_hop_implicit_subscription_skips_spent_logins_without_an_attempt() {
    with_clean_provider_test_env(|| {
        enter_test_runtime().block_on(async {
            let _quota_cleanup = RemoteQuotaCleanup;
            for split in [false, true] {
                let (provider, attempts, _cleanup) = account_routing_fixture(&[]);
                bind_fixture_account(&provider, &attempts, "", &[]);
                crate::usage::set_remote_account_usage(
                    vec![],
                    vec![
                        exhausted_account_snapshot("openai-otter"),
                        exhausted_account_snapshot("openai-fox"),
                    ],
                );
                let result = if split {
                    provider
                        .complete_split(&[], &[], "static", "dynamic", None)
                        .await
                } else {
                    provider.complete(&[], &[], "system", None).await
                };
                drop(result.expect("implicit OAuth is a method, not an account pin"));
                assert_eq!(*attempts.lock().unwrap(), ["openai-panda"]);
                assert_eq!(
                    auth::codex::active_account_label().as_deref(),
                    Some("openai-otter")
                );
            }
        });
    });
}

#[test]
fn first_hop_prefers_headroom_in_every_reported_window_within_a_tier() {
    with_clean_provider_test_env(|| {
        let _quota_cleanup = RemoteQuotaCleanup;
        let account = |label: &str, short: f32, long: f32| {
            serde_json::from_value(serde_json::json!({"label":label, "exhausted":false,
                "five_hour_ratio":short, "seven_day_ratio":long}))
            .unwrap()
        };
        for (short, long) in [(1.0, 0.1), (0.1, 0.99)] {
            crate::usage::set_remote_account_usage(
                vec![],
                vec![account("first", short, long), account("spare", 0.2, 0.4)],
            );
            let mut pool = crate::auth::account_pool::AccountPool::default();
            pool.members = vec!["openai:first".into(), "openai:spare".into()];
            assert_eq!(pool.ordered_members(), ["openai:spare", "openai:first"]);
            pool.set_priority("openai:first", 0);
            assert_eq!(pool.ordered_members()[0], "openai:first");
        }
    });
}

#[test]
fn first_hop_skips_a_ready_login_that_cannot_serve_the_model() {
    with_clean_provider_test_env(|| {
        enter_test_runtime().block_on(async {
            let (provider, attempts, _cleanup) = account_routing_fixture(&[]);
            bind_fixture_account(&provider, &attempts, "", &[]);
            let _quota_cleanup = RemoteQuotaCleanup;
            crate::usage::set_remote_account_usage(
                vec![],
                vec![exhausted_account_snapshot("openai-otter")],
            );
            models::record_model_unavailable_for_scope("openai-fox", "gpt-5.4", "not eligible");
            let result = provider.complete(&[], &[], "system", None).await;
            models::clear_model_unavailable_for_scope("openai-fox", "gpt-5.4");
            drop(result.unwrap());
            assert_eq!(*attempts.lock().unwrap(), ["openai-panda"]);
            assert_eq!(provider.model(), "gpt-5.4");
        });
    });
}
