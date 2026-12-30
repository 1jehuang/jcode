// Remote mode is process-wide and cannot be disabled on disconnect. Use the
// real local probe and denial paths in the isolated provider test home instead.
struct LoginQuota(&'static str);

impl Drop for LoginQuota {
    fn drop(&mut self) {
        if self.0.starts_with("claude-") {
            crate::usage::invalidate_anthropic_usage_reset_state(Some(self.0));
        } else {
            futures::executor::block_on(crate::usage::invalidate_openai_usage_reset_state(Some(
                self.0,
            )));
        }
    }
}

fn exhausted_login(label: &'static str) -> LoginQuota {
    let reset = (chrono::Utc::now() + chrono::Duration::hours(2)).timestamp_millis() as u64;
    crate::usage::record_openai_quota_denial(label, reset, std::time::Instant::now());
    LoginQuota(label)
}

fn reported_usage(label: &'static str, short: f32, long: f32) -> LoginQuota {
    use crate::usage::{OpenAIUsageData, OpenAIUsageWindow};
    let window = |ratio| OpenAIUsageWindow {
        name: "fixture".into(),
        usage_ratio: ratio,
        resets_at: None,
    };
    crate::usage::store_openai_usage(
        format!("label:{label}"),
        OpenAIUsageData {
            five_hour: Some(window(short)),
            seven_day: Some(window(long)),
            fetched_at: Some(std::time::Instant::now()),
            ..Default::default()
        },
    );
    LoginQuota(label)
}

#[test]
fn first_hop_implicit_subscription_skips_spent_logins_without_an_attempt() {
    with_clean_provider_test_env(|| {
        enter_test_runtime().block_on(async {
            for split in [false, true] {
                let (provider, attempts, _cleanup) = account_routing_fixture(&[]);
                bind_fixture_account(&provider, &attempts, "", &[]);
                let _quota = [
                    exhausted_login("openai-otter"),
                    exhausted_login("openai-fox"),
                ];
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
        for (short, long) in [(1.0, 0.1), (0.1, 0.99)] {
            let _quota = [
                reported_usage("first", short, long),
                reported_usage("spare", 0.2, 0.4),
            ];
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
            let _quota = exhausted_login("openai-otter");
            models::record_model_unavailable_for_scope("openai-fox", "gpt-5.4", "not eligible");
            let result = provider.complete(&[], &[], "system", None).await;
            models::clear_model_unavailable_for_scope("openai-fox", "gpt-5.4");
            drop(result.unwrap());
            assert_eq!(*attempts.lock().unwrap(), ["openai-panda"]);
            assert_eq!(provider.model(), "gpt-5.4");
        });
    });
}
