use super::{
    WidgetProviderKind, WidgetRouteInfo, remote_oauth_widget_usage,
    remote_oauth_widget_usage_for_route,
};
use crate::tui::info_widget::{AuthMethod, UsageProvider};
use crate::usage::AccountUsageSnapshot;

#[test]
fn startup_usage_slot_waits_for_account_binding_even_with_cached_quotas() {
    for runtime_pending in [false, true] {
        for usage_received in [false, true] {
            assert!(!super::startup_usage_slot_pending(
                false,
                runtime_pending,
                usage_received
            ));
            assert_eq!(
                super::startup_usage_slot_pending(true, runtime_pending, usage_received),
                runtime_pending || !usage_received,
            );
        }
    }
}

fn snapshot() -> AccountUsageSnapshot {
    AccountUsageSnapshot {
        additional_windows: Vec::new(),
        label: "solosystems".into(),
        email: None,
        exhausted: false,
        primary_label: Some("5-hour".into()),
        five_hour_ratio: Some(1.0),
        secondary_label: Some("7-day".into()),
        seven_day_ratio: Some(0.0),
        five_hour_resets_at: Some("2099-01-01T00:00:00Z".into()),
        seven_day_resets_at: Some("2099-01-06T00:00:00Z".into()),
        resets_at: Some("2099-01-01T00:00:00Z".into()),
        error: None,
    }
}

fn providers() -> [(UsageProvider, &'static str); 2] {
    [
        (UsageProvider::Anthropic, "claude-oauth"),
        (UsageProvider::OpenAI, "openai-oauth"),
    ]
}

#[test]
fn remote_sidebar_usage_uses_daemon_label_without_saved_route() {
    for (provider, method) in providers() {
        let stale_route = format!("{method}@stale-personal-account");
        for route in [None, Some(stale_route.as_str())] {
            let info = remote_oauth_widget_usage_for_route(
                provider,
                route,
                Some("solosystems"),
                false,
                None,
                |label| {
                    assert_eq!(label, "solosystems");
                    Some(snapshot())
                },
            );
            assert_eq!(info.provider, provider);
            assert!(info.available);
            assert_eq!(info.five_hour, 1.0);
        }
    }
}

#[test]
fn remote_sidebar_usage_uses_bound_label_not_global_account() {
    for (provider, method) in providers() {
        let route = format!("{method}@solosystems");
        let info = remote_oauth_widget_usage_for_route(
            provider,
            Some(&route),
            None,
            false,
            Some(42.0),
            |label| {
                assert_eq!(label, "solosystems");
                Some(snapshot())
            },
        );
        assert_eq!(info.provider, provider);
        assert!(info.available);
        assert_eq!(info.primary_limit_label.as_deref(), Some("5-hour"));
        assert_eq!(info.five_hour, 1.0);
        assert_eq!(info.seven_day, 0.0);
        assert_eq!(info.output_tps, Some(42.0));
        assert_eq!(info.five_hour_resets_at, snapshot().five_hour_resets_at);
        assert_eq!(info.seven_day_resets_at, snapshot().seven_day_resets_at);
    }
}

#[test]
fn remote_sidebar_usage_without_bound_account_never_looks_up_global_usage() {
    for (provider, method) in providers() {
        for route in [
            None,
            Some(method),
            Some("anthropic-api-key"),
            Some("openai-api-key"),
        ] {
            for label in [None, Some(""), Some("bad\nlabel")] {
                let info = remote_oauth_widget_usage_for_route(
                    provider,
                    route,
                    label,
                    false,
                    Some(42.0),
                    |_| panic!("unbound route must not look up another account"),
                );
                assert_eq!(info.provider, provider);
                assert!(!info.available);
                assert!(!info.limit_reached);
                assert_eq!(info.output_tps, Some(42.0));
                assert!(info.primary_limit_label.is_none());
                assert!(info.secondary_limit_label.is_none());
                assert!(info.five_hour_resets_at.is_none());
                assert!(info.seven_day_resets_at.is_none());
            }
        }
    }
}

#[test]
fn remote_sidebar_usage_missing_daemon_account_does_not_retry_saved_route() {
    for (provider, method) in providers() {
        let route = format!("{method}@stale-personal-account");
        let info = remote_oauth_widget_usage_for_route(
            provider,
            Some(&route),
            Some("missing-daemon-account"),
            false,
            None,
            |label| {
                assert_eq!(label, "missing-daemon-account");
                None
            },
        );
        assert!(!info.available);
        assert!(!info.limit_reached);
        assert!(info.primary_limit_label.is_none());
        assert!(info.secondary_limit_label.is_none());
    }
}

#[test]
fn remote_sidebar_usage_preserves_weekly_only_and_unavailable_snapshots() {
    for (provider, _) in providers() {
        let mut usage = snapshot();
        usage.five_hour_ratio = None;
        usage.primary_label = None;
        let info = remote_oauth_widget_usage(provider, Some(&usage), false, None);
        assert!(info.available);
        assert!(info.primary_limit_label.is_none());
        assert_eq!(info.secondary_limit_label.as_deref(), Some("7-day"));
        assert_eq!(info.seven_day, 0.0);
        assert_eq!(info.seven_day_resets_at, usage.seven_day_resets_at);
        for error in ["HTTP 429", "HTTP 401", "connection failed"] {
            usage.error = Some(error.into());
            let info = remote_oauth_widget_usage(provider, Some(&usage), false, None);
            assert!(!info.available);
            assert!(
                !info.limit_reached,
                "a fetch failure is not a quota rejection"
            );
        }
        let missing = remote_oauth_widget_usage(provider, None, true, None);
        assert!(!missing.available);
        assert!(missing.limit_reached);
    }
}

#[test]
fn remote_sidebar_usage_does_not_invent_missing_windows_or_resets() {
    for (provider, _) in providers() {
        let mut usage = snapshot();
        usage.five_hour_ratio = None;
        usage.seven_day_ratio = None;
        let info = remote_oauth_widget_usage(provider, Some(&usage), false, None);
        assert!(!info.available);
        assert!(info.primary_limit_label.is_none());
        assert!(info.secondary_limit_label.is_none());
        assert!(info.five_hour_resets_at.is_none());
        assert!(info.seven_day_resets_at.is_none());
    }
}

#[test]
fn remote_anthropic_widget_missing_usage_never_falls_back_to_local_getter() {
    let mut app = super::super::tests::create_test_app();
    let route = WidgetRouteInfo {
        provider: WidgetProviderKind::Anthropic,
        is_remote: true,
    };
    for label in [None, Some("remote-anthropic-missing-snapshot-test")] {
        app.remote_provider_oauth_account_label = label.map(str::to_string);
        app.session.route_api_method = Some("claude-oauth".into());
        let info = app
            .widget_usage_info(route, AuthMethod::AnthropicOAuth)
            .unwrap();
        assert_eq!(info.provider, UsageProvider::Anthropic);
        assert!(!info.available);
        assert!(!info.limit_reached);
        assert!(info.primary_limit_label.is_none());
        assert!(info.secondary_limit_label.is_none());
        assert!(info.five_hour_resets_at.is_none());
        assert!(info.seven_day_resets_at.is_none());
    }
    assert!(app.widget_usage_info(route, AuthMethod::Unknown).is_none());
    let api = app
        .widget_usage_info(route, AuthMethod::AnthropicApiKey)
        .unwrap();
    assert_eq!(api.provider, UsageProvider::CostBased);
}

#[derive(Clone)]
struct SelectedClaudeAccount(&'static str);

#[async_trait::async_trait]
impl crate::provider::Provider for SelectedClaudeAccount {
    async fn complete(
        &self,
        _messages: &[crate::message::Message],
        _tools: &[crate::message::ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> anyhow::Result<crate::provider::EventStream> {
        anyhow::bail!("This fixture must not call a provider")
    }
    fn name(&self) -> &str {
        "claude"
    }
    fn model(&self) -> String {
        "claude-sonnet-4-6".into()
    }
    fn active_explicit_credential(&self) -> Option<jcode_provider_core::ResolvedCredential> {
        Some(jcode_provider_core::ResolvedCredential::Oauth)
    }
    fn oauth_account_label(&self) -> Option<String> {
        Some("requested-old-account".into())
    }
    fn serving_oauth_account_label(&self) -> Option<String> {
        Some(self.0.into())
    }
    fn fork(&self) -> std::sync::Arc<dyn crate::provider::Provider> {
        std::sync::Arc::new(self.clone())
    }
}

#[test]
fn selected_claude_panel_tracks_serving_account_and_never_borrows_other_quota() {
    use crate::tui::TuiState;
    const CHILD: &str = "JCODE_SELECTED_PANEL_CHILD";
    if jcode_env::var_os(CHILD).is_none() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let tmp = root.path().join("tmp");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&tmp).unwrap();
        let name = format!(
            "{}::selected_claude_panel_tracks_serving_account_and_never_borrows_other_quota",
            module_path!()
        );
        let output = jcode_env::command(std::env::current_exe().unwrap())
            .args([
                "--exact",
                name.split_once("::").unwrap().1,
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .env("JCODE_HOME", home)
            .env("TMPDIR", tmp)
            .env("JCODE_TEST_SESSION", "1")
            .env_remove("JCODE_SOCKET")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed;"));
        return;
    }
    assert_eq!(jcode_env::var("JCODE_TEST_SESSION").as_deref(), Ok("1"));
    let quota = |label: &str, ratio: f32, error: Option<&str>| {
        serde_json::from_value(serde_json::json!({
        "label": label, "exhausted": false, "primary_label": "5-hour", "five_hour_ratio": ratio,
        "secondary_label": "Weekly", "seven_day_ratio": 0.2, "resets_at": "2099-01-01T00:00:00Z", "error": error
    })).unwrap()
    };
    crate::usage::set_remote_account_usage(
        vec![quota("work", 0.75, None), quota("personal", 0.1, None)],
        Vec::new(),
    );
    let mut app = super::super::tests::create_test_app();
    app.session.route_api_method = Some("claude-oauth@requested-old-account".into());
    for (account, ratio) in [("work", 0.75), ("personal", 0.1)] {
        app.provider = std::sync::Arc::new(SelectedClaudeAccount(account));
        let data = app.info_widget_data();
        assert_eq!(data.oauth_account_label.as_deref(), Some(account));
        let usage = data.usage_info.unwrap();
        assert!(usage.available);
        assert_eq!(usage.five_hour, ratio);
    }
    app.provider = std::sync::Arc::new(SelectedClaudeAccount("work"));
    for reports in [
        vec![quota("personal", 0.1, None)],
        vec![quota("work", 0.75, Some("stale probe failed"))],
        Vec::new(),
    ] {
        crate::usage::set_remote_account_usage(reports, Vec::new());
        let data = app.info_widget_data();
        assert_eq!(data.oauth_account_label.as_deref(), Some("work"));
        assert!(!data.usage_info.unwrap().available);
    }
    app.is_remote = true;
    app.remote_provider_name = Some("Anthropic".into());
    app.remote_provider_model = Some("claude-sonnet-4-6".into());
    app.remote_resolved_credential = Some(jcode_provider_core::ResolvedCredential::Oauth);
    app.remote_provider_oauth_account_label = Some("personal".into());
    crate::usage::set_remote_account_usage(
        vec![quota("work", 0.75, None), quota("personal", 0.1, None)],
        Vec::new(),
    );
    let remote = app.info_widget_data();
    assert_eq!(remote.oauth_account_label.as_deref(), Some("personal"));
    assert_eq!(remote.usage_info.unwrap().five_hour, 0.1);
    crate::usage::clear_remote_account_usage();
    assert!(!app.info_widget_data().usage_info.unwrap().available);
}

#[test]
fn legacy_remote_reset_is_used_only_for_a_single_known_window() {
    for (provider, _) in providers() {
        let mut usage = snapshot();
        usage.five_hour_resets_at = None;
        usage.seven_day_resets_at = None;
        let both = remote_oauth_widget_usage(provider, Some(&usage), false, None);
        assert!(both.five_hour_resets_at.is_none());
        assert!(both.seven_day_resets_at.is_none());
        usage.seven_day_ratio = None;
        let primary = remote_oauth_widget_usage(provider, Some(&usage), false, None);
        assert_eq!(primary.five_hour_resets_at, usage.resets_at);
        assert!(primary.seven_day_resets_at.is_none());
        usage.five_hour_ratio = None;
        usage.seven_day_ratio = Some(0.5);
        let secondary = remote_oauth_widget_usage(provider, Some(&usage), false, None);
        assert_eq!(secondary.seven_day_resets_at, usage.resets_at);
        assert!(secondary.five_hour_resets_at.is_none());
    }
}
