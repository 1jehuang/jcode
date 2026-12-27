use super::*;

fn source() -> ReplaySource {
    ReplaySource::new("jeremy".into(), "chat".into())
}

fn turn(key: &str) -> TurnLogEntry {
    TurnLogEntry {
        status: "200 OK".into(),
        provider: "openai".into(),
        served_account: Some(key.into()),
        ..Default::default()
    }
}

#[test]
fn host_is_only_the_validated_dashboard_authority() {
    assert_eq!(
        gateway_host("https://gw.example:444/a?token=abc"),
        Some("gw.example:444")
    );
    assert_eq!(
        gateway_host("http://127.0.0.1:8788/"),
        Some("127.0.0.1:8788")
    );
    assert_eq!(gateway_host("[::1]:8080"), Some("[::1]:8080"));
    for bad in [
        "",
        "https://user:pass@gw",
        "file:///bad",
        "https://a..b",
        "a:65536",
        "bad\naddr",
        "[what]",
    ] {
        assert_eq!(gateway_host(bad), None, "{bad:?}");
    }
}

#[test]
fn exact_session_versions_and_current_tenant_slots_only() {
    let mut snap = crate::demo_snapshot();
    let mut other = snap.session_usage[0].clone();
    other.client_version = Some("9.9.9".into());
    other.runtime_version = Some("9.9.8".into());
    snap.session_usage[0] = other.clone();
    other.session_id = "chat".into();
    other.tenant_id = "other".into();
    snap.session_usage.push(other);
    snap.session_usage.push(SessionUsageSnapshot {
        tenant_id: "jeremy".into(),
        session_id: "chat".into(),
        client_version: Some("v2.4.1-rc.2+release.private".into()),
        runtime_version: Some("1.2.3+hash".into()),
        ..Default::default()
    });
    snap.vault[0].providers = [
        "openai",
        "openai#2",
        "openai#2",
        "openai:private",
        "anthropic-api",
        "gemini#x",
        "private@example.com",
        "openrouter",
    ]
    .map(String::from)
    .into();
    let replay = |s: ReplaySource, snap: &GatewayStatusSnapshot| {
        let out = s
            .to_session(&json!({"turns":[]}), "test", &s.info(Some(snap)))
            .unwrap();
        out["replay_facts"]["startup"].clone()
    };
    let mut selected = source();
    selected.host = gateway_host("https://gw.example/secret").map(String::from);
    assert_eq!(
        replay(selected, &snap),
        json!({
            "host":"gw.example", "client_version":"v2.4.1-rc.2", "runtime_version":"v1.2.3",
            "monthly_used_pct":15, "source":"vault", "accounts":[
                {"provider":"openai", "method":null, "active":false},
                {"provider":"openai", "method":null, "active":false},
                {"provider":"openrouter", "method":null, "active":false}
            ]
        })
    );
    let unrelated = ReplaySource::new("unrelated".into(), "chat".into());
    assert_eq!(
        replay(unrelated, &snap),
        json!({
            "client_version":null, "runtime_version":null, "monthly_used_pct":null,
            "source":"unknown", "accounts":[]
        })
    );
    snap.vault.clear();
    snap.tenant_entitlements[0].limit_seconds = Some(0);
    snap.session_usage.last_mut().unwrap().client_version = Some("not-a-version".into());
    let updated = replay(source(), &snap);
    assert!(updated["client_version"].is_null());
    assert!(updated["monthly_used_pct"].is_null());
    assert_eq!(updated["accounts"], json!([]));
}

#[test]
fn saved_and_successful_receipts_are_anonymous_distinct_and_newest_first() {
    let mut s = source();
    s.turns = vec![
        turn("openai:one"),
        turn("openai:two"),
        turn("openai:one"),
        turn("anthropic-api"),
        TurnLogEntry {
            error: Some("failed".into()),
            ..turn("openai-api")
        },
    ];
    let saved = json!({"turns":[], "last_served_account":"claude:private@example.com",
        "last_served_model":"claude-opus-4", "live_progress":{"served_account":"openai:private"}});
    let file = s
        .to_session(&saved, "test", &s.info(Some(&crate::demo_snapshot())))
        .unwrap();
    assert_eq!(file["model"], "claude-opus-4");
    assert_eq!(file["provider_key"], "anthropic");
    let startup = &file["replay_facts"]["startup"];
    assert_eq!(startup["source"], "served");
    assert_eq!(
        startup["accounts"],
        json!([
            {"provider":"anthropic", "method":"oauth", "active":true},
            {"provider":"anthropic", "method":"api_key", "active":false},
            {"provider":"openai", "method":"oauth", "active":false},
            {"provider":"openai", "method":"oauth", "active":false}
        ])
    );
    for secret in ["private", "openai:", "anthropic-api", "@"] {
        assert!(!file.to_string().contains(secret));
    }
}

#[test]
fn latest_success_only_no_invented_active_login_or_requested_model() {
    let mut s = source();
    s.turns = vec![
        turn("claude:old"),
        TurnLogEntry {
            served_model: Some("gpt-5.6".into()),
            requested_model: Some("wanted".into()),
            ..turn("openai-api")
        },
        TurnLogEntry {
            status: "500 Error".into(),
            ..turn("claude:failed")
        },
    ];
    let saved = json!({"turns":[], "last_served_model":"sk-invalid-fixture"});
    let replay = |s: &ReplaySource| {
        s.to_session(&saved, "test", &SessionInfo::default())
            .unwrap()
    };
    let file = replay(&s);
    assert_eq!(file["model"], "gpt-5.6");
    assert_eq!(file["provider_key"], "openai");
    let accounts = &file["replay_facts"]["startup"]["accounts"];
    assert_eq!(
        accounts[0],
        json!({"provider":"openai", "method":"api_key", "active":true})
    );
    s.turns[1].served_account = None;
    s.turns[1].served_model = None;
    let file = replay(&s);
    assert!(file.get("model").is_none());
    assert_eq!(
        file["replay_facts"]["startup"]["accounts"],
        json!([
            {"provider":"anthropic", "method":"oauth", "active":false}
        ])
    );
}

#[test]
fn both_sources_are_capped_without_overwriting_status_metadata() {
    let mut snap = crate::demo_snapshot();
    snap.vault[0].providers = (2..30).map(|n| format!("openai#{n}")).collect();
    let mut s = ReplaySource::new("jeremy".into(), "sess_jcode_main".into());
    for n in [0, 30] {
        s.turns = (0..n).map(|i| turn(&format!("openai:{i}"))).collect();
        let saved =
            json!({"turns":[], "last_served_account":"unrecognized", "last_served_model":"other"});
        let out = s.to_session(&saved, "test", &s.info(Some(&snap))).unwrap();
        assert_eq!(out["model"], "sonnet");
        assert_eq!(out["provider_key"], "anthropic");
        let accounts = out["replay_facts"]["startup"]["accounts"]
            .as_array()
            .unwrap();
        assert_eq!(accounts.len(), 16);
        assert!(accounts.iter().all(|a| a["active"] == false));
    }
}
