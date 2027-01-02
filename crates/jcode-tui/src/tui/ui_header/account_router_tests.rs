use super::*;
use crate::auth::{ActiveCredential, ProviderAuth};
use chrono::{TimeDelta, Utc};

fn text(lines: Vec<Line<'static>>) -> String {
    lines
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// Keep fixtures midway between minute boundaries while the renderer reads its clock.
fn reset_after(offset: TimeDelta) -> String {
    (Utc::now() + offset + TimeDelta::seconds(30)).to_rfc3339()
}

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
        five_hour_resets_at: Some(reset_after(TimeDelta::minutes(15))),
        seven_day_resets_at: None,
        seven_day_ratio: None,
        resets_at: None,
        error: None,
    };
    let out = text(remote_inventory_lines(
        &[],
        &[account],
        "openai",
        Some("work"),
        None,
        119,
    ));
    assert!(out.contains("openai"), "{out}");
    assert!(out.contains("j***y@example.com"), "{out}");
    assert!(!out.contains("jeremy@"), "{out}");
    assert!(out.contains("85%"), "{out}");
    assert!(out.contains("↻ 15m"), "{out}");
}

#[test]
fn quota_reset_countdowns_only_show_time_remaining() {
    for (offset, expected) in [
        (TimeDelta::zero(), "1m"),
        (TimeDelta::minutes(45), "45m"),
        (TimeDelta::minutes(135), "2h 15m"),
        (TimeDelta::hours(51), "2d 3h"),
    ] {
        assert_eq!(
            inventory::reset_countdown(&reset_after(offset)).as_deref(),
            Some(expected)
        );
    }
    let now = Utc::now();
    for invalid in [
        (now - TimeDelta::days(1)).to_rfc3339(),
        now.to_rfc3339(),
        "not a date".into(),
    ] {
        assert_eq!(inventory::reset_countdown(&invalid), None);
    }
}

#[test]
fn exhausted_window_keeps_its_own_reset_before_other_times_and_banked_expiry() {
    let session = reset_after(TimeDelta::minutes(135));
    let usage = crate::usage::AccountUsageSnapshot {
        label: "work".into(),
        email: None,
        exhausted: true,
        primary_label: None,
        five_hour_ratio: Some(0.35),
        five_hour_resets_at: Some(session.clone()),
        secondary_label: None,
        seven_day_ratio: Some(1.0),
        seven_day_resets_at: Some(reset_after(TimeDelta::days(3) + TimeDelta::hours(5))),
        resets_at: Some(session),
        additional_windows: vec![crate::protocol::AccountUsageWindow {
            label: "Spark".into(),
            usage_ratio: 0.25,
            resets_at: Some(reset_after(TimeDelta::days(4) + TimeDelta::hours(8))),
        }],
        error: None,
    };
    let mut identity = detail(
        CredentialStatus::Blocked,
        "openai    界***界@example.test".into(),
        true,
    );
    append_banked_resets(
        &mut identity,
        &crate::usage::AccountBankedResets {
            available: 1,
            next_available_at: None,
            expires_at: Some(reset_after(TimeDelta::days(8))),
        },
    );
    for display_used in [false, true] {
        let reset = "resets in 3d 5h";
        let mut two_windows = remaining_bars(&usage, display_used);
        two_windows.pop();
        let typical = inline_account_row(identity.clone(), two_windows, 99);
        assert!(typical.width() <= 99);
        let out = typical.to_string();
        assert!(out.contains(reset) && out.contains("↻ 1 reset"), "{out}");
        assert!(out.contains("界***界@example.test"), "{out}");
        for width in 0u16..=180 {
            let budget = usize::from(width.saturating_sub(1));
            let row = inline_account_row(
                identity.clone(),
                remaining_bars(&usage, display_used),
                budget,
            );
            let fitted = fit_header_lines(vec![row], width);
            assert_eq!(fitted.len(), 1);
            assert!(fitted[0].width() <= budget);
            let out = text(fitted);
            if width >= 80 {
                let weekly_part = out
                    .split_once("7d ")
                    .unwrap()
                    .1
                    .split_once("Spark ")
                    .unwrap()
                    .0;
                assert!(weekly_part.contains(reset), "{width}: {out}");
                assert!(
                    weekly_part.contains(if display_used { "100%" } else { "0%" }),
                    "{out}"
                );
            }
            if width == 180 {
                assert!(out.contains("↻ 2h 15m"), "{out}");
                assert!(out.contains("↻ 4d 8h"), "{out}");
                assert!(out.contains("↻ 1 reset · exp "), "{out}");
            }
        }
    }
}

#[test]
fn inline_account_rows_prioritize_all_limits_at_80_cells() {
    let usage = crate::usage::AccountUsageSnapshot {
        label: "work".into(),
        email: Some("界界界@example.com".into()),
        exhausted: false,
        primary_label: Some("5-hour".into()),
        five_hour_ratio: Some(0.15),
        secondary_label: Some("7-day".into()),
        five_hour_resets_at: None,
        seven_day_resets_at: None,
        seven_day_ratio: Some(0.42),
        additional_windows: vec![crate::protocol::AccountUsageWindow {
            label: "Fable 7d".into(),
            usage_ratio: 0.73,
            resets_at: None,
        }],
        resets_at: None,
        error: None,
    };
    for display_used in [false, true] {
        let mut identity = detail(
            CredentialStatus::Available,
            "anthropic 界***界@example.com".into(),
            true,
        );
        identity
            .spans
            .push(Span::raw(" · ↻ 2 resets · exp tomorrow"));
        let render = |budget| {
            inline_account_row(
                identity.clone(),
                remaining_bars(&usage, display_used),
                budget,
            )
        };
        for budget in [79, 119, 239] {
            let fitted = render(budget);
            assert!(fitted.width() <= budget);
            let rendered = text(vec![fitted]);
            for label in ["5h", "7d", "Fable 7d"] {
                assert!(rendered.contains(label), "{rendered}");
            }
            for percent in if display_used {
                ["15%", "42%", "73%"]
            } else {
                ["85%", "58%", "27%"]
            } {
                assert!(rendered.contains(percent), "{rendered}");
            }
        }
        let narrow = render(39);
        assert!(narrow.width() <= 39);
        assert!(text(vec![narrow]).contains('…'));
        assert!(text(vec![render(239)]).contains("2 resets"));
    }
}

#[test]
fn account_headers_render_all_usage_windows_and_fit_unicode_widths() {
    let mut usage = crate::usage::AccountUsageSnapshot {
        label: "work".into(),
        email: Some("界界@example.com".into()),
        exhausted: false,
        primary_label: Some("session".into()),
        five_hour_ratio: Some(0.15),
        secondary_label: Some("7-day".into()),
        five_hour_resets_at: None,
        seven_day_resets_at: None,
        seven_day_ratio: Some(0.42),
        additional_windows: vec![
            crate::protocol::AccountUsageWindow {
                label: "Fable 7d".into(),
                usage_ratio: 0.73,
                resets_at: None,
            },
            crate::protocol::AccountUsageWindow {
                label: "Spark 界".into(),
                usage_ratio: 0.91,
                resets_at: None,
            },
            crate::protocol::AccountUsageWindow {
                label: "future model / month".into(),
                usage_ratio: 0.32,
                resets_at: None,
            },
        ],
        resets_at: None,
        error: None,
    };
    for display_used in [false, true] {
        let rendered = text(vec![remaining_bar(&usage, display_used).unwrap()]);
        for label in [
            "session",
            "7d",
            "Fable 7d",
            "Spark 界",
            "future model / month",
        ] {
            assert!(rendered.contains(label), "{rendered}");
        }
        for percent in if display_used {
            [15, 42, 73, 91, 32]
        } else {
            [85, 58, 27, 9, 68]
        } {
            assert!(rendered.contains(&format!("{percent}%")), "{rendered}");
        }
    }
    for (anthropic, openai, provider) in [
        (vec![], vec![usage.clone()], "openai"),
        (vec![usage.clone()], vec![], "anthropic"),
    ] {
        for width in [0u16, 1, 2, 8, 24, 40, 80, 120, 240] {
            let rows = remote_inventory_lines(
                &anthropic,
                &openai,
                provider,
                Some("work"),
                None,
                usize::from(width.saturating_sub(1)),
            );
            let fitted = fit_header_lines(rows, width);
            assert_eq!(
                fitted.len(),
                1,
                "identity and all quotas share one logical row"
            );
            for result in &fitted {
                assert!(result.width() <= usize::from(width.saturating_sub(1)));
            }
            if width >= 120 {
                let rendered = text(fitted);
                for label in [
                    "session",
                    "7d",
                    "Fable 7d",
                    "Spark 界",
                    "future model / month",
                ] {
                    assert!(rendered.contains(label), "width={width}: {rendered}");
                }
            }
        }
    }
    // One malformed window must not hide the valid windows that follow it.
    usage.five_hour_ratio = Some(f32::NAN);
    usage.seven_day_ratio = None;
    let rendered = text(vec![remaining_bar(&usage, false).unwrap()]);
    assert!(!rendered.contains("session"));
    assert!(rendered.contains("Fable 7d"));
    assert!(rendered.contains("future model / month"));
}

fn auth() -> AuthStatus {
    AuthStatus {
        anthropic: ProviderAuth {
            state: AuthState::Available,
            has_oauth: true,
            oauth_state: AuthState::Available,
            has_api_key: true,
        },
        openai: AuthState::Available,
        openai_has_oauth: true,
        openai_oauth_state: AuthState::Available,
        openai_has_api_key: true,
        openrouter: AuthState::Available,
        ..Default::default()
    }
}

fn login(provider: &'static str, label: &str, email: &str) -> OAuthLogin {
    OAuthLogin {
        provider,
        label: label.into(),
        email: Some(email.into()),
        active: true,
    }
}

fn snapshot_fixture() -> Inventory {
    Inventory {
        logins: vec![login("openai", "work", "alice@example.com")],
        pool: AccountPool {
            members: vec!["openai:work".into()],
            priorities: [("openai:work".into(), 1)].into_iter().collect(),
            ..Default::default()
        },
        expired: vec![("openai", "old".into())],
        startup_limits: Vec::new(),
        antigravity: None,
        openai_key: None,
        openai_remaining_usd: None,
    }
}

#[test]
fn a_locked_inventory_cache_is_waited_for() {
    // `refreshing` keeps the read from starting a worker that loads real logins.
    let cache: &'static Mutex<InventoryCache> = Box::leak(Box::new(Mutex::new(InventoryCache {
        inventory: Arc::new(snapshot_fixture()),
        refreshing: true,
        ..Default::default()
    })));
    let held = cache.lock().unwrap();
    let (started, reading) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        started.send(()).unwrap();
        read_inventory(cache)
    });
    reading.recv().unwrap();
    // Too short a wait can only hide a failure, never cause one.
    std::thread::sleep(Duration::from_millis(50));
    drop(held);
    assert_eq!(reader.join().unwrap().logins.len(), 1);
}

#[test]
fn monthly_key_cap_is_only_on_the_local_openai_key_row() {
    let mut inventory = snapshot_fixture();
    inventory
        .pool
        .members
        .extend(["openai-api".into(), "anthropic-api".into()]);
    let render = |inventory: &Inventory| {
        inventory_lines(
            &auth(),
            ActiveCredentialOverrides::default(),
            inventory,
            "openai",
            None,
            Some("openai-api"),
            119,
        )
    };
    let before = render(&inventory);
    assert!(!text(before.clone()).contains("monthly cap"));
    inventory.openai_remaining_usd = Some(12.3456);
    let after = render(&inventory);
    assert_eq!(before.len(), after.len());
    for (old, new) in before.iter().zip(&after) {
        let line = text(vec![new.clone()]);
        if line.contains("openai") && line.contains("API key") {
            assert!(line.starts_with("> "), "{line}");
            assert!(line.ends_with("monthly cap: ~$12.35 left"), "{line}");
        } else {
            assert_eq!(new, old);
        }
    }
    assert_eq!(text(after.clone()).matches("monthly cap").count(), 1);
    for width in [0, 1, 20, 40, 60, 80, 120] {
        let fitted = fit_header_lines(after.clone(), width);
        assert_eq!(fitted.len(), after.len());
        assert!(
            fitted
                .iter()
                .all(|row| row.width() <= usize::from(width.saturating_sub(1)))
        );
    }
    inventory.openai_remaining_usd = Some(0.0);
    assert!(text(render(&inventory)).contains("monthly cap: ~$0.00 left"));
    let remote = remote_inventory_lines(&[], &[], "openai", None, Some("openai-api"), 119);
    assert!(!text(remote).contains("monthly cap"));
}

#[test]
fn antigravity_quota_groups_models_into_shared_pools() {
    let model = |id: &str, remaining: Option<u16>, reset: &str| {
        crate::provider::antigravity::CatalogModel {
            id: id.into(),
            display_name: None,
            reset_time: Some(reset.into()),
            tag_title: None,
            model_provider: None,
            max_tokens: None,
            max_output_tokens: None,
            recommended: false,
            available: true,
            remaining_fraction_milli: remaining,
        }
    };
    let pools = inventory::antigravity_quota_pools(&[
        model("claude-opus-5-5-high", Some(1000), "b"),
        model("gemini-4-neon-high", Some(984), "a"),
        model("gemini-3.8-flash-low", Some(984), "a"),
        model("gemini-4-argon-low", Some(500), "c"),
        model("tab_flash_lite_preview", Some(1000), "a"),
        model("gemini-4-carbon-disabled", None, "a"),
    ]);
    let labels: Vec<_> = pools.iter().map(|(l, u, _)| (l.as_str(), *u)).collect();
    assert_eq!(labels, [("Gemini", 16), ("Argon", 500), ("Claude", 0)]);
}

#[test]
fn inventory_snapshots_share_storage_instead_of_deep_copying() {
    let mut cache = InventoryCache::default();
    assert!(cache.replace_inventory(snapshot_fixture()));
    let original = cache.snapshot();
    let mut legacy_copies = 0;
    for _ in 0..1_000 {
        let legacy = (*original).clone();
        legacy_copies += usize::from(legacy.logins.as_ptr() != original.logins.as_ptr());
        let shared = cache.snapshot();
        assert!(Arc::ptr_eq(&shared, &original));
        assert_eq!(shared.logins.as_ptr(), original.logins.as_ptr());
        assert_eq!(shared.pool.members.as_ptr(), original.pool.members.as_ptr());
        assert_eq!(shared.expired.as_ptr(), original.expired.as_ptr());
    }
    assert_eq!(legacy_copies, 1_000);
    eprintln!("inventory login-vector copies across 1000 reads: legacy={legacy_copies}, shared=0");
}

#[test]
fn inventory_snapshot_publication_preserves_exact_invalidation() {
    let mut cache = InventoryCache::default();
    assert!(!cache.replace_inventory(Inventory::default()));
    assert!(cache.replace_inventory(snapshot_fixture()));
    let original = cache.snapshot();
    assert!(!cache.replace_inventory(snapshot_fixture()));
    assert!(Arc::ptr_eq(&original, &cache.snapshot()));

    for change in 0..3 {
        let mut changed = snapshot_fixture();
        match change {
            0 => changed.logins[0].active = false,
            1 => changed.pool.members.clear(),
            _ => changed.expired.clear(),
        }
        assert!(cache.replace_inventory(changed));
        assert!(!Arc::ptr_eq(&original, &cache.snapshot()));
        assert!(cache.replace_inventory(snapshot_fixture()));
    }
    // A published update cannot mutate a snapshot already held by a frame.
    assert!(*original == snapshot_fixture());
}

#[test]
fn inventory_shared_snapshot_preserves_header_output() {
    let direct = snapshot_fixture();
    let mut cache = InventoryCache::default();
    assert!(cache.replace_inventory(snapshot_fixture()));
    let snapshot = cache.snapshot();
    let active = ActiveCredentialOverrides {
        openai: Some(ActiveCredential::OAuth),
        anthropic: Some(ActiveCredential::OAuth),
    };
    for provider in ["openai", "anthropic"] {
        for selected in [None, Some("work"), Some("other")] {
            for width in [0u16, 1, 20, 40, 80, 120] {
                let budget = usize::from(width.saturating_sub(1));
                let expected =
                    inventory_lines(&auth(), active, &direct, provider, selected, None, budget);
                let actual =
                    inventory_lines(&auth(), active, &snapshot, provider, selected, None, budget);
                assert_eq!(actual, expected);
                assert_eq!(
                    fit_header_lines(actual, width),
                    fit_header_lines(expected, width)
                );
            }
        }
    }
}

#[test]
fn router_inventory_follows_pool_order_within_priority_without_promoting_active() {
    let inventory = Inventory {
        logins: vec![
            login("claude", "a", "alice@example.com"),
            login("openai", "a", "anna@example.com"),
            login("openai", "b", "bob@example.com"),
        ],
        pool: AccountPool {
            members: vec![
                "openai:b".into(),
                "claude:a".into(),
                "openai-api".into(),
                "openai:a".into(),
            ],
            excluded: vec![],
            priorities: [("openai-api".into(), 1)].into_iter().collect(),
            ..Default::default()
        },
        ..Default::default()
    };
    let lines = inventory_lines(
        &auth(),
        ActiveCredentialOverrides {
            openai: Some(ActiveCredential::OAuth),
            anthropic: Some(ActiveCredential::OAuth),
        },
        &inventory,
        "openai",
        Some("a"),
        None,
        119,
    );
    let rendered = text(lines.clone());
    assert_eq!(lines.len(), 4, "{rendered}");
    assert!(text(vec![lines[0].clone()]).contains("b***b@example.com"));
    assert!(text(vec![lines[1].clone()]).contains("a***e@example.com"));
    assert!(text(vec![lines[2].clone()]).contains("API key"));
    assert!(text(vec![lines[3].clone()]).contains("a***a@example.com"));
    assert_eq!(lines[3].spans[1].content, "○");
    assert_eq!(lines[0].spans[1].content, "○");
    assert_eq!(rendered.matches('●').count(), 1);
    assert_eq!(lines[3].spans[0].content, "> ");
    assert_eq!(rendered.matches('>').count(), 1);
    for (index, line) in lines.iter().enumerate() {
        let state = if index == 2 {
            AuthState::Available
        } else {
            AuthState::NotConfigured
        };
        assert_eq!(line.spans[1].style.fg, Some(auth_dot_color(state)));
    }
    for word in [
        "active",
        "standby",
        "fallback",
        "manual",
        "alice@example.com",
        "bob@example.com",
        "anthropic-api",
    ] {
        assert!(!rendered.contains(word), "{rendered}");
    }
}

#[test]
fn router_inventory_hides_excluded_and_manual_credentials_even_if_active() {
    let inventory = Inventory {
        logins: vec![
            login("openai", "excluded", "secret@example.com"),
            login("claude", "a", "alice@example.com"),
        ],
        pool: AccountPool {
            members: vec!["openrouter".into()],
            excluded: vec!["openai:excluded".into()],
            ..Default::default()
        },
        ..Default::default()
    };
    let rendered = text(inventory_lines(
        &auth(),
        ActiveCredentialOverrides {
            openai: Some(ActiveCredential::ApiKey),
            anthropic: None,
        },
        &inventory,
        "openai",
        Some("excluded"),
        None,
        119,
    ));
    assert!(rendered.contains("openrouter"));
    assert!(rendered.contains("API key"));
    assert!(rendered.contains("a***e@example.com"));
    assert!(!rendered.contains("openai"));
    assert!(!rendered.contains("s***t@example.com"));
    assert_eq!(rendered.matches("API key").count(), 1);
}

#[test]
fn router_inventory_default_subscriptions_and_expiry_are_account_scoped() {
    let mut status = auth();
    status.openai_oauth_state = AuthState::Expired;
    let inventory = Inventory {
        logins: vec![
            login("openai", "old", "old@example.com"),
            login("openai", "bound", "new@example.com"),
        ],
        expired: vec![("openai", "old".into())],
        ..Default::default()
    };
    let lines = inventory_lines(
        &status,
        ActiveCredentialOverrides {
            openai: Some(ActiveCredential::OAuth),
            anthropic: None,
        },
        &inventory,
        "openai",
        Some("bound"),
        None,
        119,
    );
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].spans[1].content, "◐");
    assert_eq!(
        lines[0].spans[1].style.fg,
        Some(auth_dot_color(AuthState::Expired))
    );
    assert_eq!(lines[0].spans[0].content, "  ");
    assert_eq!(lines[1].spans[0].content, "> ");
    assert_eq!(lines[1].spans[1].content, "○");
    assert_eq!(
        lines[1].spans[1].style.fg,
        Some(auth_dot_color(AuthState::NotConfigured))
    );
    assert!(!text(lines).contains("API key"));
}

#[test]
fn router_inventory_selection_is_independent_of_status() {
    for state in [
        AuthState::Available,
        AuthState::Expired,
        AuthState::NotConfigured,
    ] {
        for selected in [false, true] {
            let row = detail(state, "credential".into(), selected);
            assert_eq!(row.spans[0].content, if selected { "> " } else { "  " });
            assert_eq!(row.spans[1].content, auth_dot_char(state));
            assert_eq!(row.spans[1].style.fg, Some(auth_dot_color(state)));
            assert_eq!(row.width(), 14);
        }
    }
}

#[test]
fn router_priorities_only_dim_original_identity_colors_and_fit_narrow_headers() {
    let usage = crate::usage::AccountUsageSnapshot {
        additional_windows: Vec::new(),
        label: "one".into(),
        email: None,
        exhausted: false,
        primary_label: Some("5h".into()),
        five_hour_ratio: Some(0.48),
        secondary_label: None,
        five_hour_resets_at: None,
        seven_day_resets_at: None,
        seven_day_ratio: None,
        resets_at: None,
        error: None,
    };
    for selected in [false, true] {
        let mut row = detail(
            AuthState::Available,
            "openai 界界@example.com".into(),
            selected,
        );
        row.spans
            .extend(remaining_bar(&usage, false).unwrap().spans);
        let high = priority_row(row.clone(), 20, &[20, 30, 90]);
        let low = priority_row(row.clone(), 90, &[20, 30, 90]);
        assert_eq!(low.spans[2].content, row.spans[2].content);
        assert_eq!(high.spans[2].style.fg, row.spans[2].style.fg);
        assert_eq!(low.spans[..2], row.spans[..2]);
        assert_eq!(low.spans[3..], row.spans[3..]);
        assert_ne!(high.spans[2].style.fg, low.spans[2].style.fg);
        assert_eq!(
            high.spans[2].style.fg,
            priority_row(row.clone(), 0, &[0, 1, 2]).spans[2].style.fg
        );
        assert_eq!(
            high.spans[2].style.fg,
            priority_row(row.clone(), 90, &[90]).spans[2].style.fg
        );
        for width in [0, 1, 4, 12, 24, 40, 80] {
            let fitted = fit_header_lines(vec![low.clone()], width);
            assert!(fitted[0].width() <= usize::from(width.saturating_sub(1)));
        }
    }
}

#[test]
fn router_inventory_usability_requires_account_scoped_evidence() {
    let mut usage = crate::usage::AccountUsageSnapshot {
        additional_windows: Vec::new(),
        label: "one".into(),
        email: None,
        exhausted: false,
        primary_label: Some("5h".into()),
        five_hour_ratio: Some(0.48),
        secondary_label: None,
        five_hour_resets_at: None,
        seven_day_resets_at: None,
        seven_day_ratio: None,
        resets_at: None,
        error: None,
    };
    assert_eq!(
        oauth_credential_status(false, None),
        CredentialStatus::Unknown
    );
    assert_eq!(
        oauth_credential_status(true, None),
        CredentialStatus::Attention
    );
    assert_eq!(
        oauth_credential_status(false, Some(&usage)),
        CredentialStatus::Available
    );
    usage.exhausted = true;
    assert_eq!(
        oauth_credential_status(false, Some(&usage)),
        CredentialStatus::Blocked
    );
    usage.exhausted = false;
    usage.five_hour_ratio = Some(1.0);
    assert_eq!(
        oauth_credential_status(false, Some(&usage)),
        CredentialStatus::Blocked
    );
    usage.five_hour_ratio = Some(0.48);
    usage.seven_day_ratio = Some(1.0);
    assert_eq!(
        oauth_credential_status(false, Some(&usage)),
        CredentialStatus::Blocked
    );
    usage.seven_day_ratio = None;
    for error in [
        "Usage API error (401 Unauthorized): invalid token",
        "API error (401 Unauthorized)",
        "HTTP 401",
    ] {
        usage.error = Some(error.into());
        assert_eq!(
            oauth_credential_status(false, Some(&usage)),
            CredentialStatus::Blocked,
            "{error}"
        );
    }
    // Probe failures cannot make old quota values look authoritative.
    usage.exhausted = true;
    for error in [
        "timeout",
        "API error (403 Forbidden)",
        "API error (429 Too Many Requests)",
        "API error (500): body mentions 401 Unauthorized",
        "HTTP 4010",
    ] {
        usage.error = Some(error.into());
        assert_eq!(
            oauth_credential_status(false, Some(&usage)),
            CredentialStatus::Unknown,
            "{error}"
        );
    }
    usage.error = None;
    usage.exhausted = false;
    for ratio in [None, Some(f32::NAN), Some(-0.1), Some(1.1)] {
        usage.five_hour_ratio = ratio;
        assert_eq!(
            oauth_credential_status(false, Some(&usage)),
            CredentialStatus::Unknown
        );
    }
    for (status, dot, color) in [
        (
            CredentialStatus::Available,
            "●",
            auth_dot_color(AuthState::Available),
        ),
        (
            CredentialStatus::Attention,
            "◐",
            auth_dot_color(AuthState::Expired),
        ),
        (CredentialStatus::Blocked, "●", rgb(255, 100, 100)),
        (
            CredentialStatus::Unknown,
            "○",
            auth_dot_color(AuthState::NotConfigured),
        ),
    ] {
        for selected in [false, true] {
            let row = detail(status, "credential".into(), selected);
            assert_eq!(row.spans[0].content, if selected { "> " } else { "  " });
            assert_eq!(row.spans[1].content, dot);
            assert_eq!(row.spans[1].style.fg, Some(color));
            assert_eq!(row.width(), 14);
        }
    }
}

#[test]
fn router_inventory_empty_and_unknown_identities_remain_private() {
    assert_eq!(masked_identity(None), "Email unavailable");
    assert_eq!(
        masked_identity(Some("secret-not-an-email")),
        "Email unavailable"
    );
    assert_eq!(masked_identity(Some("a@bad\ndomain")), "Email unavailable");
    assert_eq!(masked_identity(Some("éx@example.com")), "é*@example.com");
    let rendered = text(inventory_lines(
        &AuthStatus::default(),
        ActiveCredentialOverrides::default(),
        &Inventory::default(),
        "",
        None,
        None,
        119,
    ));
    assert!(rendered.contains("No auto-routing accounts"));
    assert!(rendered.contains("/login"));
}

#[test]
fn router_inventory_missing_usage_has_explicit_safe_status() {
    assert_eq!(usage_status_label(None), "limits pending");
    let mut usage = crate::usage::AccountUsageSnapshot {
        additional_windows: Vec::new(),
        label: "test".into(),
        email: None,
        exhausted: false,
        primary_label: None,
        five_hour_ratio: None,
        secondary_label: None,
        five_hour_resets_at: None,
        seven_day_resets_at: None,
        seven_day_ratio: None,
        resets_at: None,
        error: None,
    };
    assert_eq!(usage_status_label(Some(&usage)), "limits not reported");
    for (error, expected) in [
        (
            "Usage temporarily rate limited (429)",
            "usage throttled, retrying soon",
        ),
        (
            "Couldn't fetch usage (429: lookup throttled)",
            "usage throttled, retrying soon",
        ),
        (
            "Usage authentication failed (401)",
            "usage fetch needs login",
        ),
        ("secret transport diagnostic", "usage fetch failed"),
    ] {
        usage.error = Some(error.into());
        assert_eq!(usage_status_label(Some(&usage)), expected);
        assert!(remaining_bar(&usage, false).is_none());
    }
    usage.error = Some("Usage authentication failed (401)".into());
    assert_eq!(
        oauth_credential_status(false, Some(&usage)),
        CredentialStatus::Blocked
    );
}

#[test]
fn banked_expiry_colors_cover_boundaries_and_unknown() {
    let now = chrono::DateTime::parse_from_rfc3339("2026-11-06T08:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    for (hours, expected) in [
        (-1, Color::Rgb(255, 100, 100)),
        (24, Color::Rgb(255, 100, 100)),
        (25, Color::Rgb(255, 180, 80)),
        (72, Color::Rgb(255, 180, 80)),
        (73, Color::Rgb(230, 210, 100)),
        (168, Color::Rgb(230, 210, 100)),
        (169, Color::Rgb(100, 210, 130)),
    ] {
        let expiry = (now + chrono::Duration::hours(hours)).to_rfc3339();
        assert_eq!(banked_expiry_color(Some(&expiry), now), expected);
    }
    for expiry in [None, Some("invalid")] {
        assert_eq!(banked_expiry_color(expiry, now), Color::Rgb(120, 190, 255));
    }
}

#[test]
fn banked_resets_suffix_shows_count_or_next_unlock() {
    let suffix = |banked| {
        let mut row = Line::default();
        append_banked_resets(&mut row, banked);
        row.to_string()
    };
    let ready = crate::usage::AccountBankedResets {
        available: 2,
        next_available_at: None,
        expires_at: None,
    };
    assert_eq!(suffix(&ready), " · ↻ 2 resets");
    let expiring = crate::usage::AccountBankedResets {
        available: 1,
        next_available_at: None,
        expires_at: Some("2099-01-01T00:00:00Z".into()),
    };
    assert!(suffix(&expiring).starts_with(" · ↻ 1 reset · exp "));
    let spent = crate::usage::AccountBankedResets {
        available: 0,
        next_available_at: Some("2099-01-01T00:00:00Z".into()),
        expires_at: None,
    };
    assert!(suffix(&spent).starts_with(" · ↻ in "));
    let none = crate::usage::AccountBankedResets {
        available: 0,
        next_available_at: None,
        expires_at: None,
    };
    assert!(suffix(&none).is_empty());
}

#[test]
fn router_inventory_weekly_only_usage_shows_reported_window() {
    let mut usage = crate::usage::AccountUsageSnapshot {
        additional_windows: Vec::new(),
        label: "weekly-only".into(),
        email: None,
        exhausted: false,
        primary_label: None,
        five_hour_ratio: None,
        secondary_label: Some("7-day window".into()),
        five_hour_resets_at: None,
        seven_day_resets_at: None,
        seven_day_ratio: Some(0.0),
        resets_at: None,
        error: None,
    };
    let bar = remaining_bar(&usage, false).unwrap();
    assert_eq!(bar.spans[0].content, "7d ");
    assert!(text(vec![bar]).contains("100% left"));
    usage.seven_day_ratio = Some(1.0);
    assert!(text(vec![remaining_bar(&usage, false).unwrap()]).contains("0% left"));
    usage.resets_at = Some(reset_after(TimeDelta::minutes(135)));
    assert!(
        text(vec![remaining_bar(&usage, false).unwrap()]).contains("0% left · resets in 2h 15m")
    );
    usage.five_hour_ratio = Some(0.5);
    assert!(!text(vec![remaining_bar(&usage, false).unwrap()]).contains("2h 15m"));
    usage.five_hour_ratio = None;
    for ratio in [None, Some(f32::NAN), Some(-0.1), Some(1.1)] {
        usage.seven_day_ratio = ratio;
        assert!(remaining_bar(&usage, false).is_none());
    }
    usage.seven_day_ratio = Some(0.0);
    usage.error = Some("Usage unavailable".into());
    let stale = text(vec![remaining_bar(&usage, false).unwrap()]);
    assert!(stale.contains("100% left"));
    assert!(stale.contains("7d stale"));
    assert!(stale.contains("usage fetch failed"));
}

#[test]
fn router_inventory_remaining_bar_rejects_unknown_and_invalid_usage() {
    let mut usage = crate::usage::AccountUsageSnapshot {
        additional_windows: Vec::new(),
        label: "one".into(),
        email: None,
        exhausted: false,
        primary_label: Some("5h".into()),
        five_hour_ratio: Some(0.48),
        secondary_label: None,
        five_hour_resets_at: None,
        seven_day_resets_at: None,
        seven_day_ratio: None,
        resets_at: None,
        error: None,
    };
    let bar = remaining_bar(&usage, false).unwrap();
    assert!(text(vec![bar.clone()]).contains("52% left"));
    assert!(text(vec![bar.clone()]).contains('▰'));
    assert!(text(vec![bar.clone()]).contains('▱'));
    assert!(!text(vec![bar.clone()]).contains('['));
    assert_eq!(bar.spans[0].content, "5h ");
    let shared = crate::tui::info_widget::render_usage_limit_bar("5h", 48, 52, None, 22, false);
    assert_eq!(bar.spans[1..], shared.spans[1..]);
    assert!(text(vec![remaining_bar(&usage, true).unwrap()]).contains("48% used"));
    for ratio in [None, Some(f32::NAN), Some(-0.1), Some(1.1)] {
        usage.five_hour_ratio = ratio;
        assert!(remaining_bar(&usage, false).is_none());
    }
    usage.five_hour_ratio = Some(0.0);
    usage.error = Some("HTTP 429".into());
    let stale = text(vec![remaining_bar(&usage, false).unwrap()]);
    assert!(stale.contains("100% left"));
    assert!(stale.contains("5h stale"));
    assert!(stale.contains("usage throttled, retrying soon"));
    usage.error = Some("HTTP 429 (retry at 2099-01-01T00:00:00Z)".into());
    let stale = text(vec![remaining_bar(&usage, false).unwrap()]);
    assert!(stale.contains("usage throttled, retry in "), "{stale}");
    usage.error = Some("HTTP 429".into());
    assert_eq!(
        oauth_credential_status(false, Some(&usage)),
        CredentialStatus::Unknown
    );
}
