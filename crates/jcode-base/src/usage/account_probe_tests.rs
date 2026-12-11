use super::*;

#[test]
fn test_account_usage_probe_prefers_best_available_alternative() {
    let probe = AccountUsageProbe {
        provider: MultiAccountProviderKind::OpenAI,
        current_label: "work".to_string(),
        accounts: vec![
            AccountUsageSnapshot {
                additional_windows: Vec::new(),
                label: "work".to_string(),
                email: Some("work@example.com".to_string()),
                exhausted: true,
                primary_label: None,
                five_hour_ratio: Some(1.0),
                secondary_label: None,
                seven_day_ratio: Some(1.0),
                five_hour_resets_at: None,
                seven_day_resets_at: None,
                resets_at: Some("2026-01-01T00:00:00Z".to_string()),
                error: None,
            },
            AccountUsageSnapshot {
                additional_windows: Vec::new(),
                label: "backup".to_string(),
                email: Some("backup@example.com".to_string()),
                exhausted: false,
                primary_label: None,
                five_hour_ratio: Some(0.45),
                secondary_label: None,
                seven_day_ratio: Some(0.10),
                five_hour_resets_at: None,
                seven_day_resets_at: None,
                resets_at: Some("2026-01-01T01:00:00Z".to_string()),
                error: None,
            },
            AccountUsageSnapshot {
                additional_windows: Vec::new(),
                label: "secondary".to_string(),
                email: Some("secondary@example.com".to_string()),
                exhausted: false,
                primary_label: None,
                five_hour_ratio: Some(0.70),
                secondary_label: None,
                seven_day_ratio: Some(0.20),
                five_hour_resets_at: None,
                seven_day_resets_at: None,
                resets_at: Some("2026-01-01T02:00:00Z".to_string()),
                error: None,
            },
        ],
    };

    let best = probe
        .best_available_alternative()
        .expect("expected alternative account");
    assert_eq!(best.label, "backup");

    let guidance = probe.switch_guidance().expect("expected switch guidance");
    assert!(guidance.contains("`backup`"));
    assert!(guidance.contains("/account openai switch backup"));
}
