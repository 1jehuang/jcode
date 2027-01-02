use super::*;
use crate::session_columns::closed_status_color;

#[test]
fn only_a_visible_foreground_spinner_requests_fast_ticks() {
    let snap = Snapshot::prepare(demo_snapshot());
    let table = |page: session_columns::SessionPage, width, cursor| {
        session_columns::render_session_rows(&snap, width, 1, page.view(cursor, true, 100), None).1
    };
    use session_columns::SessionPage::*;
    assert!(table(Activity, 120, 0));
    assert!(!table(Activity, 120, usize::MAX));
    assert!(!table(Accounts, 65, 0));
    assert!(table(Accounts, 160, 0));
    let state = DashboardState {
        snapshot: Some(snap),
        ..Default::default()
    };
    let mut terminal = Terminal::new(TestBackend::new(120, 34)).unwrap();
    for tab in [1, 2, 3, 6] {
        let view = View {
            tabs: [tab, 0],
            ..View::default()
        };
        terminal.draw(|f| assert!(!draw(f, &view, &state))).unwrap();
    }
}

#[test]
fn frames_share_indexes_but_new_polls_replace_the_whole_generation() {
    let mut raw = demo_snapshot();
    let mut state = DashboardState {
        snapshot: Some(Snapshot::prepare(raw.clone())),
        gateway_url: "demo".into(),
        demo: true,
        poll_count: 1,
        ..Default::default()
    };
    let displayed = state.clone();
    let before = displayed.snapshot.as_ref().unwrap();
    assert!(Arc::ptr_eq(before, state.snapshot.as_ref().unwrap()));
    assert_eq!(before.live_count, live_sessions(&raw).len());
    assert_eq!(before.baseline.as_deref(), Some("1.2.1"));
    raw.session_usage[0].stable_version_at_use = Some("1.10.0".into());
    raw.working_sessions = Some(vec![("another".into(), "new".into())]);
    raw.vault[0].email = None;
    state.snapshot = Some(Snapshot::prepare(raw));
    let after = state.snapshot.as_ref().unwrap();
    assert_eq!(before.email("jeremy"), "jeremy@example.com");
    assert_eq!(after.email("jeremy"), "Email unavailable");
    assert_eq!(after.baseline.as_deref(), Some("1.10.0"));
    assert_eq!(
        session_columns::selected_session(before, 0).unwrap().1,
        "sess_jcode_main"
    );
    assert_eq!(
        session_columns::selected_session(after, 0).unwrap().1,
        "new"
    );
}

#[test]
fn offscreen_clients_and_workers_scroll_and_timeline_stops_at_the_viewport() {
    let mut raw = demo_snapshot();
    for i in 0..100 {
        let id = format!("session_{i}");
        let mut worker = raw.active_workers[0].clone();
        worker.session_id = id.clone();
        raw.active_workers.push(worker);
        let mut client = raw.connected_clients[0].clone();
        client.session_id = id;
        raw.connected_clients.push(client);
    }
    let snap = Snapshot::prepare(raw);
    for height in 0..6 {
        assert!(onboarding_lines(&snap, now_unix_s(), 120, height).len() <= height);
    }
    let state = DashboardState {
        snapshot: Some(snap),
        gateway_url: "demo".into(),
        demo: true,
        poll_count: 1,
        ..Default::default()
    };
    for tab in [1, 2] {
        let view = View {
            tabs: [tab, 0],
            cursor: [usize::MAX, 0],
            zoom: true,
            ..View::default()
        };
        let out = dump(&view, &state, 120, 20).unwrap();
        assert!(
            out.contains("session_99") && !out.contains("sess_jcode_main"),
            "{out}"
        );
    }
}

/// Include sessions with no version baseline, duplicate tenants and long event lists.
fn large_fleet() -> GatewayStatusSnapshot {
    let mut snap = demo_snapshot();
    for i in 0..500 {
        let tenant = format!("tenant-{i:04}");
        let mut person = snap.onboarding[0].clone();
        person.tenant_id = tenant.clone();
        person.events = person.events.iter().cycle().take(20).cloned().collect();
        snap.onboarding.push(person);
        let mut account = snap.tenant_entitlements[0].clone();
        account.tenant_id = tenant.clone();
        account.email = Some(format!("{tenant}@example.com"));
        snap.tenant_entitlements.push(account);
        let mut worker = snap.active_workers[0].clone();
        worker.tenant_id = tenant.clone();
        snap.active_workers.push(worker);
        let mut client = snap.connected_clients[0].clone();
        client.tenant_id = tenant.clone();
        snap.connected_clients.push(client);
        for n in 0..10 {
            let mut usage = snap.session_usage[0].clone();
            usage.tenant_id = tenant.clone();
            usage.session_id = format!("session-{n}");
            usage.last_prompt = Some("A long prompt preview ".repeat(12));
            usage.last_error = None;
            if n % 2 == 0 {
                usage.stable_version_at_use = None;
            }
            let mut closed = snap.closed_sessions[0].clone();
            closed.tenant_id = tenant.clone();
            closed.session_id = usage.session_id.clone();
            snap.closed_sessions.push(closed);
            snap.session_usage.push(usage);
        }
    }
    snap
}

fn report(label: &str, mut samples: Vec<Duration>) {
    samples.sort_unstable();
    eprintln!("{label}: p50 {:?} p95 {:?}", samples[9], samples[18]);
}

/// The old generation can be expensive to release even after publication.
/// Measure all three stages separately from network or terminal latency.
#[test]
#[ignore = "manual dashboard latency benchmark"]
fn large_dashboard_refresh() {
    let body = serde_json::to_vec(&large_fleet()).unwrap();
    eprintln!("status: {} bytes", body.len());
    let (mut decode, mut index, mut retire) = (vec![], vec![], vec![]);
    for n in 0..21 {
        let start = Instant::now();
        let raw = admin::decode_status(&body).unwrap();
        let decoded = Instant::now();
        let snap = Snapshot::prepare(raw);
        let indexed = Instant::now();
        drop(std::hint::black_box(snap));
        if n > 0 {
            retire.push(indexed.elapsed());
            index.push(indexed - decoded);
            decode.push(decoded - start);
        }
    }
    report("decode", decode);
    report("index", index);
    report("retire", retire);
}

/// Time the same snapshot handoff and draw as the interactive loop.
#[test]
#[ignore = "manual dashboard latency benchmark"]
fn large_dashboard_frames() {
    let state = DashboardState {
        snapshot: Some(Snapshot::prepare(large_fleet())),
        gateway_url: "demo".into(),
        demo: true,
        poll_count: 1,
        ..Default::default()
    };
    let mut terminal = Terminal::new(TestBackend::new(220, 60)).unwrap();
    let mut viewport = session_columns::Viewport::default();
    enum Scenario {
        Cold,
        Scroll,
        Cursor,
        Spinner,
    }
    use Scenario::*;
    for (label, tabs, scenario) in [
        ("sessions cold", [0, 0], Cold),
        ("sessions", [0, 0], Scroll),
        ("sessions cursor", [0, 0], Cursor),
        ("sessions spinner", [0, 0], Spinner),
        ("accounts cold", [4, 0], Cold),
        ("accounts", [4, 0], Scroll),
        ("environments", [5, 0], Scroll),
        ("clients", [1, 0], Scroll),
        ("workers", [2, 0], Scroll),
        ("onboarding", [3, 5], Scroll),
    ] {
        let mut view = View {
            tabs,
            ..View::default()
        };
        let mut samples = Vec::new();
        for n in 0..21 {
            view.cursor[0] = match scenario {
                Cold => {
                    viewport = session_columns::Viewport::default();
                    400 + n
                }
                Scroll => 400 + n,
                Cursor => 1 + n,
                Spinner => 0,
            };
            let start = Instant::now();
            let frame = state.clone();
            terminal
                .draw(|f| {
                    draw_cached(f, &view, &frame, &mut viewport);
                })
                .unwrap();
            drop(frame);
            if n > 0 {
                samples.push(start.elapsed());
            }
        }
        report(label, samples);
    }
}

#[test]
fn tenant_labels_use_email_and_never_fall_back_to_ids() {
    let mut snapshot = demo_snapshot();
    assert_eq!(
        Snapshot::prepare(snapshot.clone()).email("jeremy"),
        "jeremy@example.com"
    );
    assert_eq!(
        Snapshot::prepare(snapshot.clone()).email("opaque-tenant-id"),
        "Email unavailable"
    );
    snapshot.vault[0].email = Some("  ".into());
    assert_eq!(
        Snapshot::prepare(snapshot.clone()).email("jeremy"),
        "Email unavailable"
    );
    snapshot
        .tenant_entitlements
        .retain(|e| e.tenant_id != "jeremy");
    snapshot
        .tenant_entitlements
        .push(jcode_serverless::gateway::TenantEntitlementSnapshot {
            email: Some("new@user.dev".into()),
            tenant_id: "jeremy".into(),
            account_created_at_unix_s: None,
            remaining_seconds: None,
            limit_seconds: None,
            plan: None,
        });
    assert_eq!(
        Snapshot::prepare(snapshot.clone()).email("jeremy"),
        "new@user.dev"
    );
}

#[test]
fn all_tenant_tables_render_email_instead_of_opaque_ids() {
    let mut snapshot = demo_snapshot();
    for client in &mut snapshot.connected_clients {
        client.tenant_id = "opaque-private-id".into();
    }
    for worker in &mut snapshot.active_workers {
        worker.tenant_id = "opaque-private-id".into();
    }
    for turn in &mut snapshot.recent_turns {
        turn.tenant_id = "opaque-private-id".into();
    }
    snapshot.vault = vec![VaultTenantSummary {
        tenant_id: "opaque-private-id".into(),
        email: Some("operator@example.com".into()),
        providers: vec!["anthropic".into()],
    }];
    let mut state = DashboardState {
        snapshot: Some(Snapshot::prepare(snapshot.clone())),
        gateway_url: "demo".into(),
        demo: true,
        poll_count: 1,
        ..Default::default()
    };
    for (panel, tab) in [
        (Panel::Workers, 0),
        (Panel::Workers, 1),
        (Panel::Workers, 2),
        (Panel::Runtime, 1),
    ] {
        let mut view = View {
            focus: panel,
            zoom: true,
            ..View::default()
        };
        view.tabs[panel as usize] = tab;
        let output = dump(&view, &state, 120, 34).unwrap();
        assert!(output.contains("operator@example.com"), "{output}");
        assert!(!output.contains("opaque-private-id"));
    }
    snapshot.vault[0].email = None;
    state.snapshot = Some(Snapshot::prepare(snapshot));
    let output = dump(&View::default(), &state, 120, 34).unwrap();
    assert!(output.contains("Email unavailable"));
    assert!(!output.contains("opaque-private-id"));
}

#[test]
fn sessions_show_exact_age_or_unknown_and_scroll_past_live_rows() {
    let mut snap = demo_snapshot();
    snap.closed_sessions[0].closed_at_unix_s = Some(100);
    snap.recent_turns[0].session_id = "legacy_session".into();
    let rows: Vec<_> = session_lines(&snap, 170, 40, 0, true, 225)
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        rows.iter().filter(|line| line.contains("Working")).count(),
        1
    );
    assert!(rows.iter().any(|line| line.contains("Idle")));
    assert!(rows.iter().all(|line| !line.contains("sess_")));
    assert!(
        rows.iter().any(|line| line.contains("Closed 2m 5s ago")),
        "{rows:#?}"
    );
    let scrolled = session_lines(&snap, 55, 1, usize::MAX, true, 225);
    assert_eq!(scrolled.len(), 2);
    let last = scrolled[1].to_string();
    assert!(last.contains("Offline") && last.contains("(?)"), "{last}");
}

#[test]
fn session_status_colors_distinguish_live_closed_and_unconfirmed_offline() {
    let mut snap = demo_snapshot();
    snap.recent_turns[0].session_id = "legacy_session".into();
    let check = |snap: &GatewayStatusSnapshot, label: &str, color| {
        for width in [60, 170] {
            let rows = session_lines(snap, width, 40, 0, true, now_unix_s());
            assert!(
                rows.iter()
                    .skip(1)
                    .filter_map(|row| row.spans.first())
                    .any(|s| s.content.contains(label) && s.style.fg == Some(color)),
                "{label} at {width}"
            );
        }
    };
    for (label, color) in [
        ("Working", GOOD),
        ("Idle", WARN),
        ("Closed", MUTED),
        ("Offline", BAD),
    ] {
        check(&snap, label, color);
    }
    snap.working_sessions = None;
    snap.active_turns = 1;
    check(&snap, "Connected", INPUT_TINT);
}

#[test]
fn closed_sessions_turn_red_when_never_answered_or_failed() {
    use jcode_serverless::gateway::SessionUsageSnapshot;
    let row = |prompt: bool, tokens: Option<u64>| SessionUsageSnapshot {
        last_prompt: prompt.then(|| "hi".into()),
        tokens,
        ..serde_json::from_value(serde_json::json!({
            "tenant_id": "t", "session_id": "s", "provider": null,
            "model": null, "tokens": null, "api_cost_usd": null
        }))
        .unwrap()
    };
    assert_eq!(closed_status_color(None), MUTED);
    assert_eq!(closed_status_color(Some(&row(false, None))), MUTED);
    assert_eq!(closed_status_color(Some(&row(true, Some(10)))), MUTED);
    assert_eq!(closed_status_color(Some(&row(true, None))), BAD);
}

#[test]
fn activity_keeps_runtime_and_client_patch_numbers_visible() {
    let mut snap = demo_snapshot();
    let usage = &mut snap.session_usage[0];
    usage.runtime_version = Some("v1.11.393+rev".into());
    usage.client_version = Some("1.11.553+release.abcdef0.au".into());
    usage.stable_version_at_use = Some("1.11.553".into());
    usage.last_error.as_mut().unwrap().at_unix_s = 100;
    for width in [56, 93, 94, 100, 118, 133, 170, 240, 320] {
        let rows = session_lines(&snap, width, 4, 1, false, 225);
        let header = rows[0].to_string();
        let row = &rows[1];
        let text = row.to_string();
        assert_eq!(row.width(), width, "{width}: {text}");
        assert!(
            header.contains("LAST ERROR") && text.contains("409"),
            "{width}: {text}"
        );
        assert_eq!(
            header.contains("RUNTIME/CLIENT"),
            width >= 94,
            "{width}: {header}"
        );
        if width >= 94 {
            assert!(text.contains("1.11.393/1.11.553"), "{width}: {text}");
            for (label, color) in [("1.11.393", WARN), ("1.11.553", GOOD)] {
                assert!(
                    row.spans
                        .iter()
                        .any(|s| s.content == label && s.style.fg == Some(color))
                );
            }
        }
    }

    snap.session_usage[0].runtime_version = Some("1.11.393-dev".into());
    snap.session_usage[0].client_version = Some("1.11.553-dev".into());
    let rows = session_lines(&snap, 240, 4, 1, false, 225);
    assert!(rows[1].to_string().contains("1.11.393-dev/1.11.553-dev"));
}

#[test]
fn sessions_reserve_last_error_even_when_unselected_and_other_columns_appear() {
    use unicode_width::UnicodeWidthStr;
    let mut snap = demo_snapshot();
    snap.session_usage[0].last_error.as_mut().unwrap().at_unix_s = 100;
    snap.closed_sessions[0].closed_at_unix_s = Some(100);
    for worker in &mut snap.active_workers {
        worker.idle_since_unix_s = Some(100);
    }
    let snap = Snapshot::prepare(snap);
    let page = session_columns::SessionPage::Activity;
    // Use the inner table width. A 102-column terminal has two border cells.
    for width in 56..=360 {
        let (rows, _) =
            session_columns::render_session_rows(&snap, width, 5, page.view(1, false, 225), None);
        let header = rows[0].to_string();
        assert!(!header.contains('…'), "{width}: {header}");
        let (heading_prefix, _) = header
            .split_once("LAST ERROR")
            .unwrap_or_else(|| panic!("{width}: {header}"));
        let row = rows
            .iter()
            .find(|row| row.to_string().contains("12K↑"))
            .unwrap();
        let text = row.to_string();
        assert_eq!(rows[0].width(), width, "{width}: {header}");
        assert_eq!(row.width(), width, "{width}: {text}");
        // Account for the spinner and ellipses in the row in terminal cells.
        let prefix = text
            .split_once("!2m")
            .or_else(|| text.split_once("Open 2m"))
            .unwrap_or_else(|| panic!("{width}: {text}"))
            .0;
        assert_eq!(prefix.width(), heading_prefix.width(), "{width}: {text}");
        assert!(
            row.spans
                .iter()
                .any(|s| s.style.fg == Some(BAD) && s.content.contains("409")),
            "{width}: {text}"
        );
        assert!(
            text.contains("$0.083") && text.contains("3> Run"),
            "{width}: {text}"
        );
        assert!(
            rows[2].to_string().trim_end().ends_with('-'),
            "{width}: {}",
            rows[2]
        );
        if width == 100 {
            assert!(
                header.starts_with("STATUS ") && header.contains("EMAIL"),
                "{header}"
            );
            assert!(
                text.contains("409: select") && text.contains("1.2.1/1.5.0-dev"),
                "{text}"
            );
            assert!(rows[2].to_string().starts_with("● Idle 2m"));
            assert!(rows.iter().any(|r| r.to_string().starts_with("Closed 2m")));
        }
    }
}

#[test]
fn last_error_shows_age_and_selected_detail_even_on_narrow_terminals() {
    let mut snap = demo_snapshot();
    snap.session_usage[0].last_error.as_mut().unwrap().at_unix_s = 100;
    let key = (
        &*snap.session_usage[0].tenant_id,
        &*snap.session_usage[0].session_id,
    );
    let cursor = live_sessions(&snap).iter().position(|k| *k == key).unwrap();
    for (width, now, age) in [(135, 225, "2m"), (60, 3700, "1h"), (120, 90, "0s")] {
        let rows = session_lines(&snap, width, 4, cursor, true, now);
        assert!(rows.len() <= 5);
        if width >= 110 {
            assert!(rows[0].to_string().contains("LAST ERROR"));
            assert!(rows.iter().any(|r| {
                let line = r.to_string();
                line.contains(&format!("Open {age} ago 409"))
                    || line.contains(&format!("!{age} 409"))
            }));
        }
        assert!(rows.last().unwrap().to_string().starts_with(&format!(
            "Open · 0123456789ab · {age} ago: 409: selected serverless"
        )));
    }
    snap.session_usage[0].last_error = None;
    let rows = session_lines(&snap, 135, 4, cursor, true, 225);
    assert!(
        rows.iter()
            .skip(1)
            .all(|r| r.to_string().trim_end().ends_with('-'))
    );
}

#[test]
fn keyboard_focus_cycles_between_sessions_and_runtime() {
    let mut view = View::default();
    let mut refresh = false;
    for (key, panel, tab) in [
        (KeyCode::Left, Panel::Workers, "Errors"),
        (KeyCode::Left, Panel::Workers, "History"),
        (KeyCode::Tab, Panel::Runtime, "AWS Host"),
        (KeyCode::Right, Panel::Runtime, "Vault"),
        (KeyCode::Tab, Panel::Workers, "History"),
        (KeyCode::BackTab, Panel::Runtime, "Vault"),
    ] {
        assert!(view.on_key(key, KeyModifiers::NONE, &mut refresh));
        assert_eq!(view.focus, panel);
        assert_eq!(panel.tabs()[view.tabs[panel as usize]], tab);
    }

    let mut raw = demo_snapshot();
    raw.vault.truncate(1);
    let mut second = raw.vault[0].clone();
    second.tenant_id = "second".into();
    second.email = Some("second@example.com".into());
    raw.vault.push(second);
    let state = DashboardState {
        snapshot: Some(Snapshot::prepare(raw)),
        ..Default::default()
    };
    view.cursor[Panel::Runtime as usize] = 1;
    for focus in [Panel::Runtime, Panel::Workers] {
        view.focus = focus;
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        terminal
            .draw(|f| {
                draw(f, &view, &state);
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let highlighted = (0..40u16).any(|y| {
            let row: String = (0..120u16).map(|x| buffer[(x, y)].symbol()).collect();
            row.contains("second@example.com")
                && (0..120u16)
                    .any(|x| buffer[(x, y)].bg == SELECTION && buffer[(x, y)].symbol() == "s")
        });
        assert_eq!(highlighted, focus == Panel::Runtime);
    }
}

#[test]
fn dump_renders_cleanly_at_standard_and_narrow_widths() {
    let state = DashboardState {
        gateway_url: "http://ec2-serverless.internal:8788".to_string(),
        demo: true,
        snapshot: Some(Snapshot::prepare(demo_snapshot())),
        aws_host: Some(AwsHostStatus {
            region: "us-east-1".to_string(),
            state: "not_provisioned".to_string(),
            instance_id: None,
            name: None,
            instance_type: None,
            public_ip: None,
            az: None,
            detail: "No EC2 instance named *serverless* yet".to_string(),
        }),
        last_fetch_unix_s: now_unix_s(),
        poll_count: 1,
        ..Default::default()
    };
    let view = View::default();

    let wide = dump(&view, &state, 135, 34).unwrap();
    assert!(wide.contains("Jcode Serverless Runtime"));
    assert!(wide.contains("Workers"));
    assert!(wide.contains("Sessions · Clients · Workers · Tenants"));
    assert!(!wide.contains("Turns · Latency"));
    let sessions_border = wide
        .lines()
        .find(|line| line.contains("Sessions ·"))
        .unwrap();
    assert_eq!(sessions_border.chars().position(|c| c == '╮'), Some(134));
    assert!(wide.contains("AWS Host"));
    let expanded = dump(&view, &state, 320, 34).unwrap();
    assert!(expanded.contains("LAST PROMPT") && expanded.contains("LAST ERROR"));
    let worker = expanded.lines().find(|line| line.contains("12K↑")).unwrap();
    assert!(worker.contains("serverless"), "{worker}");
    let wider = dump(&view, &state, 170, 34).unwrap();
    assert!(wider.contains("DIR / REPO"));
    assert!(
        wider.contains("CPU% RAM DISK") && wider.contains("7.2% 42.0M 1.5M"),
        "{wider}"
    );
    for value in [
        "TOKENS",
        "API EST $",
        "MODEL",
        "PROVIDER",
        "12K↑ 840↓",
        "$0.083",
        "sonnet",
        "PROMPT",
        "LAST ERROR",
        "RUNTIME/CLIENT",
        "1.2.1/1.5.0-dev",
        "PLAN TITLE",
        "Linux",
        "Test suite",
        "1.5.0-dev",
        "Runtime v1.2.2",
        "3> Run t",
    ] {
        assert!(wide.contains(value), "{value}: {wide}");
    }
    assert!(wide.contains("Disk Profile: storage 384KiB · logs 32.0MiB · runtime 96.0MiB"));
    assert!(wide.contains("jeremy@example.com"));
    assert!(wide.contains("AGE") && wide.contains("84d"));
    assert_eq!(wide.lines().count(), 34);

    // Narrow terminal: must still render exact line count with zero wrapping panics.
    let narrow = dump(&view, &state, 60, 24).unwrap();
    assert_eq!(narrow.lines().count(), 24);
    for value in [
        "TOKENS",
        "API EST $",
        "12K↑ 840↓",
        "$0.083",
        "PROMPT",
        "LAST ERROR",
        "3> Run",
    ] {
        assert!(narrow.contains(value), "{narrow}");
    }

    let mut state = state;
    let mut legacy = serde_json::to_value(demo_snapshot()).unwrap();
    legacy["session_usage"][0]
        .as_object_mut()
        .unwrap()
        .remove("last_prompt");
    let old: GatewayStatusSnapshot = serde_json::from_value(legacy.clone()).unwrap();
    assert!(old.session_usage[0].last_prompt.is_none());
    legacy.as_object_mut().unwrap().remove("session_usage");
    legacy["host"]
        .as_object_mut()
        .unwrap()
        .remove("disk_profile");
    let snap: GatewayStatusSnapshot = serde_json::from_value(legacy).unwrap();
    assert!(snap.session_usage.is_empty());
    state.snapshot = Some(Snapshot::prepare(snap));
    assert!(
        dump(&view, &state, 120, 34)
            .unwrap()
            .contains("Disk Profile: Unavailable")
    );
}

#[test]
fn missing_accounting_is_not_zero_or_borrowed_from_another_tenant() {
    let mut snap = demo_snapshot();
    snap.session_usage[0].tenant_id = "another-tenant".into();
    let rows = session_lines(&snap, 140, 20, 0, false, now_unix_s());
    let row = rows
        .iter()
        .map(ToString::to_string)
        .find(|s| s.contains("Working"))
        .unwrap();
    assert!(row.contains("anthropic")); // Legacy fallback: last turn's provider only.
    assert!(!row.contains("Run the tests"));
    assert!(!row.contains("sonnet") && !row.contains("12K↑ 840↓") && !row.contains('$'));
    assert!(
        row.split_whitespace()
            .collect::<Vec<_>>()
            .windows(3)
            .any(|v| v == ["-", "-", "anthropic"])
    );
}

#[test]
fn account_columns_show_current_tenant_entitlement_not_provider_or_session_plan() {
    let mut snap = demo_snapshot();
    for w in [60, 100, 190] {
        let rows = session_columns::account_lines(&snap, w, 30, 0, false, now_unix_s());
        let line = rows
            .iter()
            .find(|l| l.to_string().contains("Demo plan"))
            .unwrap()
            .to_string();
        assert!(
            line.contains("42.5h/50h") && line.contains("Demo plan"),
            "{line}"
        );
    }
    let rows = session_lines(&snap, 190, 30, 0, false, now_unix_s());
    assert!(rows[0].to_string().contains("HOURS LEFT/TOTAL"));
    snap.tenant_entitlements[0].tenant_id = "unrelated".into();
    assert!(
        session_columns::account_lines(&snap, 100, 30, 0, false, now_unix_s())
            .iter()
            .all(|r| !r.to_string().contains("Demo plan"))
    );
    let mut view = View::default();
    for tab in [4, 0] {
        view.on_key(KeyCode::Char('u'), KeyModifiers::NONE, &mut false);
        assert_eq!(view.tabs[0], tab);
    }
}

#[test]
fn environment_page_distinguishes_client_os_from_selected_executor_at_narrow_width() {
    let snap = demo_snapshot();
    let (rows, _) = session_columns::render_session_rows(
        &Snapshot::prepare(snap),
        58,
        20,
        session_columns::SessionPage::Environments.view(0, true, now_unix_s()),
        None,
    );
    assert!(rows[0].to_string().contains("EXEC ENV"));
    assert!(rows.iter().any(|r| {
        let text = r.to_string();
        text.contains("Linux") && text.contains("[remote] demo-runner")
    }));
}

#[test]
fn execution_env_tags_follow_reported_locality_not_the_worker_name() {
    let mut snap = demo_snapshot();
    snap.session_usage[0].execution_env = Some("jcode-cloud".into());
    for (locality, label) in [
        (Some(true), "[local] jcode-cloud"),
        (Some(false), "[remote] jcode-cloud"),
        (None, "jcode-cloud"),
    ] {
        snap.session_usage[0].execution_env_local = locality;
        let (rows, _) = session_columns::render_session_rows(
            &Snapshot::prepare(snap.clone()),
            130,
            20,
            session_columns::SessionPage::Environments.view(0, true, now_unix_s()),
            None,
        );
        assert!(
            rows.iter()
                .flat_map(|r| &r.spans)
                .any(|s| s.content == label)
        );
    }
}

#[test]
fn provider_tones_follow_login_catalog_including_custom_aliases() {
    for (id, color) in [
        ("OpenAI", GOOD),
        ("anthropic", GOOD),
        ("antigravity", GOOD),
        ("google", GOOD),
        ("groq", WARN),
        ("openrouter", WARN),
        ("compat", BAD),
        ("my-endpoint", BAD),
        ("", MUTED),
    ] {
        assert_eq!(provider_color(id), color, "{id}");
    }
}

#[test]
fn hours_and_subscription_colors_use_entitlement_values_before_clipping() {
    let mut snap = demo_snapshot();
    for (left, plan, quota_color, tier_color) in [
        (0, "free", BAD, WARN),
        (20, "pro", BAD, GOOD),
        (21, "plus", WARN, GOOD),
        (50, "max", WARN, GOOD),
        (51, "unrecognized", GOOD, ACCENT),
    ] {
        let e = &mut snap.tenant_entitlements[0];
        e.remaining_seconds = Some(left * 3600);
        e.limit_seconds = Some(100 * 3600);
        e.plan = Some(plan.into());
        let rows = session_columns::account_lines(&snap, 100, 30, 0, true, now_unix_s());
        for (text, fg) in [
            (format!("{left}h/100h"), quota_color),
            (plan.into(), tier_color),
        ] {
            assert!(
                rows.iter()
                    .flat_map(|r| &r.spans)
                    .any(|s| s.content == text && s.style.fg == Some(fg)),
                "{text}"
            );
        }
    }
}

#[test]
fn prompt_ordinal_has_its_own_color_and_legacy_previews_remain_unmodified() {
    let mut snap = demo_snapshot();
    for (n, fg) in [
        (1, BAD),
        (9, BAD),
        (10, WARN),
        (49, WARN),
        (50, GOOD),
        (999, GOOD),
    ] {
        snap.session_usage[0].prompt_count = Some(n);
        let rows = session_lines(&snap, 260, 30, 0, true, now_unix_s());
        let line = rows
            .iter()
            .find(|line| line.to_string().contains("Run the tests"))
            .unwrap();
        assert!(
            line.spans
                .iter()
                .any(|s| s.content == format!("{n}>") && s.style.fg == Some(fg))
        );
        assert!(
            line.spans
                .iter()
                .any(|s| s.content == "Run the tests" && s.style.fg == Some(INK))
        );
    }
    snap.session_usage[0].prompt_count = None;
    let rows = session_lines(&snap, 260, 30, 0, true, now_unix_s());
    assert!(
        rows.iter()
            .any(|line| line.to_string().contains("Run the tests")
                && !line.to_string().contains('>'))
    );
}

#[test]
fn onboarding_rows_are_marked_and_timeline_is_shown() {
    let snap = demo_snapshot();
    let rows: Vec<String> = session_lines(&snap, 140, 20, 0, false, now_unix_s())
        .iter()
        .map(ToString::to_string)
        .collect();
    assert!(
        rows.iter()
            .any(|r| r.contains("Closed") && r.contains("◆ jeremy@")),
        "{rows:#?}"
    );
    assert!(rows.iter().filter(|r| r.contains('◆')).count() == 1);
    let text: Vec<String> =
        crate::onboarding_lines(&Snapshot::prepare(snap.clone()), now_unix_s(), 120, 20)
            .iter()
            .map(ToString::to_string)
            .collect();
    let text = text.join("\n");
    assert!(text.contains("STUCK") && text.contains("1 stuck"), "{text}");
    assert!(text.contains("grant") && text.contains("not in the uploaded vault"));
    let mut empty = snap;
    empty.onboarding.clear();
    let text =
        crate::onboarding_lines(&Snapshot::prepare(empty), now_unix_s(), 120, 20)[0].to_string();
    assert!(text.contains("no onboarding data"));
}

#[test]
fn accounts_show_only_matching_tenant_feedback() {
    let mut snap = demo_snapshot();
    snap.onboarding[0].feedback = Some(jcode_serverless::gateway::ExperienceFeedback {
        rating: Some(4),
        comment: "Fast setup".into(),
    });
    let rows = session_columns::account_lines(&snap, 160, 30, 0, false, now_unix_s());
    assert!(rows[0].to_string().contains("FEEDBACK"));
    assert!(
        rows.iter()
            .any(|r| r.to_string().contains("4/5 Fast setup"))
    );
    snap.onboarding[0].tenant_id = "unrelated".into();
    assert!(
        session_columns::account_lines(&snap, 160, 30, 0, true, now_unix_s())
            .iter()
            .all(|r| !r.to_string().contains("Fast setup"))
    );
}
