use super::{ProviderUsage, jcode_usage_report, upsert_provider_usage};

fn jcode_me(memory_used: u64, upgrade: bool) -> crate::subscription_api::SubscriptionMe {
    serde_json::from_value(serde_json::json!({
        "account_id": "a", "email": "e@example.com", "tier": "plus", "status": "active",
        "jev_usage": {
            "memory": {"used": memory_used, "limit": 1000},
            "browser": {"used": 10, "limit": 2000},
            "resets_at": "2026-09-27T00:00:00.000Z",
            "upgrade_tier": if upgrade { serde_json::json!("pro") } else { serde_json::Value::Null },
            "upgrade_url": if upgrade { serde_json::json!("https://jcode.sh/pricing") } else { serde_json::Value::Null }
        }
    }))
    .unwrap()
}

#[test]
fn jcode_usage_shows_monthly_inference_spending_and_remaining() {
    let mut me = jcode_me(100, true);
    me.usage.used_usd = 12.5;
    me.usage.budget_usd = 50.0;
    me.usage.resets_at = Some("2026-11-01T00:00:00Z".into());
    let report = jcode_usage_report(&me);
    assert_eq!(report.limits.len(), 3);
    let inference = &report.limits[0];
    assert_eq!(inference.name, "Inference spending limit (monthly)");
    assert_eq!(inference.usage_percent, 25.0);
    assert_eq!(inference.resets_at, me.usage.resets_at);
    assert!(
        report
            .extra_info
            .contains(&("Inference spending limit remaining".into(), "$37.50".into()))
    );
    assert!(
        report
            .extra_info
            .contains(&("Inference spending".into(), "$12.50 / $50.00".into()))
    );
    assert_eq!(report.limits[1].name, "Memory recall (daily)");
    assert!(!report.hard_limit_reached);
    assert!(report.extra_info.iter().all(|(key, _)| key != "Upgrade"));
}

#[test]
fn jcode_usage_monthly_limit_exhaustion_clamps_remaining() {
    for used in [50.0, 60.0] {
        let mut me = jcode_me(100, false);
        me.usage.used_usd = used;
        me.usage.budget_usd = 50.0;
        let report = jcode_usage_report(&me);
        assert!(report.hard_limit_reached);
        assert_eq!(report.limits[0].usage_percent, (used * 2.0) as f32);
        assert!(
            report
                .extra_info
                .contains(&("Inference spending limit remaining".into(), "$0.00".into()))
        );
    }
}

#[test]
fn jcode_usage_unknown_monthly_budget_is_not_exhausted() {
    for budget in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        let mut me = jcode_me(100, false);
        me.usage.used_usd = 10.0;
        me.usage.budget_usd = budget;
        let report = jcode_usage_report(&me);
        assert_eq!(report.limits.len(), 2);
        assert!(!report.hard_limit_reached);
        assert!(
            report
                .extra_info
                .iter()
                .all(|(key, _)| key != "Inference spending limit remaining")
        );
        me.jev_usage.as_mut().unwrap().memory.used = 1000;
        assert!(jcode_usage_report(&me).hard_limit_reached);
    }
}

#[test]
fn jcode_usage_replaces_subscription_placeholder() {
    let mut reports = vec![ProviderUsage {
        provider_name: crate::subscription_catalog::JCODE_PROVIDER_DISPLAY_NAME.to_string(),
        ..Default::default()
    }];
    let report = jcode_usage_report(&jcode_me(100, true));
    let expected_limits = report.limits.len();

    upsert_provider_usage(&mut reports, report);

    assert_eq!(reports.len(), 1, "subscription must render only one card");
    assert_eq!(reports[0].limits.len(), expected_limits);
    assert!(reports[0].extra_info.iter().any(|(key, _)| key == "Plan"));
}

#[test]
fn jcode_usage_shows_daily_allowances_without_upsell_when_low() {
    let report = jcode_usage_report(&jcode_me(100, true));
    assert_eq!(
        report.provider_name,
        crate::subscription_catalog::JCODE_PROVIDER_DISPLAY_NAME
    );
    assert_eq!(report.limits.len(), 2);
    assert_eq!(report.limits[0].name, "Memory recall (daily)");
    assert!((report.limits[0].usage_percent - 10.0).abs() < 0.01);
    assert!(!report.hard_limit_reached);
    assert!(report.extra_info.iter().all(|(key, _)| key != "Upgrade"));
}

#[test]
fn jcode_usage_suggests_upgrade_near_and_at_the_limit() {
    let near = jcode_usage_report(&jcode_me(850, true));
    let hint = near
        .extra_info
        .iter()
        .find(|(key, _)| key == "Upgrade")
        .unwrap();
    assert!(hint.1.contains("https://jcode.sh/pricing"));
    assert!(!near.hard_limit_reached);
    let full = jcode_usage_report(&jcode_me(1000, true));
    assert!(full.hard_limit_reached);
    // The top plan has nowhere to upgrade, so no hint is shown.
    let top = jcode_usage_report(&jcode_me(1000, false));
    assert!(top.extra_info.iter().all(|(key, _)| key != "Upgrade"));
}

#[test]
fn jcode_usage_tolerates_older_gateways_without_jev_usage() {
    let me: crate::subscription_api::SubscriptionMe = serde_json::from_value(serde_json::json!({
        "account_id": "a", "email": "e", "tier": "pro", "status": "active"
    }))
    .unwrap();
    let report = jcode_usage_report(&me);
    assert!(report.limits.is_empty());
    assert_eq!(report.extra_info[0].0, "Plan");
}
