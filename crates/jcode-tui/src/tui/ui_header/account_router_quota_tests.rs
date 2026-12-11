use super::tests::text;
use super::*;

#[test]
fn remote_rows_mask_email_and_show_quota() {
    let account = crate::usage::AccountUsageSnapshot {
        additional_windows: Vec::new(),
        label: "work".into(),
        email: Some("jeremy@example.com".into()),
        exhausted: false,
        primary_label: Some("5-hour".into()),
        five_hour_ratio: Some(0.15),
        secondary_label: None,
        seven_day_ratio: None,
        five_hour_resets_at: None,
        seven_day_resets_at: None,
        resets_at: None,
        error: None,
    };
    let out = text(remote_inventory_lines(
        &[],
        &[account],
        "openai",
        Some("work"),
    ));
    assert!(out.contains("openai"), "{out}");
    assert!(out.contains("j***y@example.com"), "{out}");
    assert!(!out.contains("jeremy@"), "{out}");
    assert!(out.contains("85%"), "{out}");
}
