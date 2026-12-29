use super::provider_catalog_tests::EnvGuard;
use super::*;

#[test]
fn merged_header_overrides_fold_user_agent_and_apply_profile_precedence() {
    let mut global = crate::config::ProviderConfig {
        user_agent: Some("global-agent/1.0".to_string()),
        ..crate::config::ProviderConfig::default()
    };
    global
        .headers
        .insert("x-tenant-id".to_string(), "global-tenant".to_string());
    global
        .headers
        .insert("x-route".to_string(), "openai".to_string());

    let mut profile = crate::config::NamedProviderConfig::default();
    profile
        .headers
        .insert("x-route".to_string(), "anthropic".to_string());

    let merged = merged_provider_header_overrides(&global, Some(&profile));
    assert_eq!(
        merged.get("User-Agent").map(String::as_str),
        Some("global-agent/1.0")
    );
    assert_eq!(
        merged.get("x-tenant-id").map(String::as_str),
        Some("global-tenant")
    );
    assert_eq!(merged.get("x-route").map(String::as_str), Some("anthropic"));

    // A profile user_agent beats the global one.
    profile.user_agent = Some("profile-agent/2.0".to_string());
    let merged = merged_provider_header_overrides(&global, Some(&profile));
    assert_eq!(
        merged.get("User-Agent").map(String::as_str),
        Some("profile-agent/2.0")
    );
    // profile user_agent is applied after profile headers, so it also beats a
    // profile headers["User-Agent"] entry.
    profile
        .headers
        .insert("User-Agent".to_string(), "header-map-agent/3.0".to_string());
    let merged = merged_provider_header_overrides(&global, Some(&profile));
    assert_eq!(
        merged.get("User-Agent").map(String::as_str),
        Some("profile-agent/2.0")
    );

    // No profile: global-only resolution.
    let merged = merged_provider_header_overrides(&global, None);
    assert_eq!(
        merged.get("User-Agent").map(String::as_str),
        Some("global-agent/1.0")
    );
    assert_eq!(merged.get("x-route").map(String::as_str), Some("openai"));
}

#[test]
fn merged_header_overrides_ignore_header_name_case() {
    let mut global = crate::config::ProviderConfig {
        user_agent: Some("global-field-agent/1.0".to_string()),
        ..crate::config::ProviderConfig::default()
    };
    global
        .headers
        .insert("x-route".to_string(), "global-table".to_string());

    // Profile writes header names in different case than the global table.
    // The profile level must still win per header name, and the profile
    // user_agent field must beat the profile's own lowercase
    // headers["user-agent"] entry.
    let mut profile = crate::config::NamedProviderConfig::default();
    profile
        .headers
        .insert("X-ROUTE".to_string(), "profile-table".to_string());
    profile.headers.insert(
        "user-agent".to_string(),
        "profile-table-agent/2.0".to_string(),
    );
    profile.user_agent = Some("profile-field-agent/3.0".to_string());

    let merged = merged_provider_header_overrides(&global, Some(&profile));
    assert_eq!(
        merged.get("User-Agent").map(String::as_str),
        Some("profile-field-agent/3.0")
    );
    let x_route = merged
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("x-route"))
        .map(|(_, value)| value.as_str());
    assert_eq!(x_route, Some("profile-table"));
    // Exactly one entry survives per header name.
    let x_route_count = merged
        .keys()
        .filter(|name| name.eq_ignore_ascii_case("x-route"))
        .count();
    assert_eq!(x_route_count, 1);
    let ua_count = merged
        .keys()
        .filter(|name| name.eq_ignore_ascii_case("user-agent"))
        .count();
    assert_eq!(ua_count, 1);

    // Within the global level, the field beats the lowercase table entry too.
    global.headers.insert(
        "user-agent".to_string(),
        "global-table-agent/9.0".to_string(),
    );
    let merged = merged_provider_header_overrides(&global, None);
    assert_eq!(
        merged.get("User-Agent").map(String::as_str),
        Some("global-field-agent/1.0")
    );
    let ua_count = merged
        .keys()
        .filter(|name| name.eq_ignore_ascii_case("user-agent"))
        .count();
    assert_eq!(ua_count, 1);
}

#[test]
fn merged_header_overrides_skip_blank_values() {
    let global = crate::config::ProviderConfig {
        user_agent: Some("   ".to_string()),
        ..crate::config::ProviderConfig::default()
    };
    let merged = merged_provider_header_overrides(&global, None);
    assert!(!merged.contains_key("User-Agent"));

    let profile = crate::config::NamedProviderConfig {
        user_agent: Some(String::new()),
        ..crate::config::NamedProviderConfig::default()
    };
    let merged = merged_provider_header_overrides(&global, Some(&profile));
    assert!(!merged.contains_key("User-Agent"));
}

#[test]
fn parse_provider_header_overrides_rejects_invalid_headers() {
    let mut overrides = std::collections::BTreeMap::new();
    overrides.insert("x-valid".to_string(), "ok".to_string());
    assert!(parse_provider_header_overrides(&overrides).is_ok());

    let mut invalid_name = overrides.clone();
    invalid_name.insert("bad header".to_string(), "x".to_string());
    assert!(parse_provider_header_overrides(&invalid_name).is_err());

    let mut invalid_value = overrides.clone();
    invalid_value.insert("x-control".to_string(), "bad\u{7}value".to_string());
    assert!(parse_provider_header_overrides(&invalid_value).is_err());
}

#[test]
fn resolved_provider_http_header_overrides_labels_errors_by_source() {
    let global = crate::config::ProviderConfig::default();
    let mut profile = crate::config::NamedProviderConfig::default();
    profile
        .headers
        .insert("bad header".to_string(), "x".to_string());

    let error = resolved_provider_http_header_overrides(&global, Some(&profile), "acme")
        .expect_err("invalid header must error");
    let message = format!("{error:#}");
    assert!(
        message.contains("acme has invalid header overrides"),
        "error must name the source: {message}"
    );

    let mut global_bad = crate::config::ProviderConfig::default();
    global_bad
        .headers
        .insert("bad header".to_string(), "x".to_string());
    let error = resolved_provider_http_header_overrides(&global_bad, None, "[provider]")
        .expect_err("invalid global header must error");
    assert!(format!("{error:#}").contains("[provider] has invalid header overrides"));
}

#[test]
fn anthropic_bridge_serializes_merged_headers_with_profile_precedence() {
    let _lock = crate::storage::lock_test_env();
    let _guard = EnvGuard::save(&[
        "JCODE_HOME",
        "JCODE_NAMED_PROVIDER_PROFILE",
        "JCODE_ANTHROPIC_API_BASE",
        "JCODE_ANTHROPIC_API_KEY_NAME",
        "JCODE_ANTHROPIC_AUTH",
        "JCODE_ANTHROPIC_AUTH_HEADER",
        "JCODE_ANTHROPIC_HEADERS",
        "JCODE_ANTHROPIC_MODEL",
        "JCODE_RUNTIME_PROVIDER",
    ]);
    let temp = tempfile::tempdir().expect("tempdir");
    crate::env::set_var("JCODE_HOME", temp.path());
    crate::config::Config::invalidate_cache();

    let config_path = crate::config::Config::path().expect("config path");
    std::fs::create_dir_all(config_path.parent().expect("config parent"))
        .expect("create config dir");
    std::fs::write(
        &config_path,
        r#"
        [provider]
        user_agent = "global-agent/1.0"

        [provider.headers]
        x-tenant-id = "global-tenant"
        x-route = "global-route"

        [providers.corporate-claude]
        type = "anthropic-compatible"
        base_url = "https://gateway.example.com/anthropic/v1/"
        auth = "bearer"
        api_key_env = "CORPORATE_CLAUDE_TOKEN"
        default_model = "claude-custom"
        user_agent = "profile-agent/2.0"

        [providers.corporate-claude.headers]
        x-route = "profile-route"
        x-extra = "extra"
        "#,
    )
    .expect("write config");

    apply_named_provider_profile_env("corporate-claude").expect("apply Anthropic profile");

    let headers: std::collections::BTreeMap<String, String> = serde_json::from_str(
        &jcode_env::var("JCODE_ANTHROPIC_HEADERS").expect("custom headers env"),
    )
    .expect("headers JSON");
    assert_eq!(
        headers.get("User-Agent").map(String::as_str),
        Some("profile-agent/2.0")
    );
    assert_eq!(
        headers.get("x-route").map(String::as_str),
        Some("profile-route")
    );
    assert_eq!(
        headers.get("x-tenant-id").map(String::as_str),
        Some("global-tenant")
    );
    assert_eq!(headers.get("x-extra").map(String::as_str), Some("extra"));

    crate::config::Config::invalidate_cache();
}

#[test]
fn anthropic_bridge_removes_headers_env_when_no_overrides_apply() {
    let _lock = crate::storage::lock_test_env();
    let _guard = EnvGuard::save(&[
        "JCODE_HOME",
        "JCODE_NAMED_PROVIDER_PROFILE",
        "JCODE_ANTHROPIC_API_BASE",
        "JCODE_ANTHROPIC_API_KEY_NAME",
        "JCODE_ANTHROPIC_AUTH",
        "JCODE_ANTHROPIC_AUTH_HEADER",
        "JCODE_ANTHROPIC_HEADERS",
        "JCODE_ANTHROPIC_MODEL",
        "JCODE_RUNTIME_PROVIDER",
    ]);
    let temp = tempfile::tempdir().expect("tempdir");
    crate::env::set_var("JCODE_HOME", temp.path());
    crate::config::Config::invalidate_cache();

    let config_path = crate::config::Config::path().expect("config path");
    std::fs::create_dir_all(config_path.parent().expect("config parent"))
        .expect("create config dir");
    std::fs::write(
        &config_path,
        r#"
        [providers.corporate-claude]
        type = "anthropic-compatible"
        base_url = "https://gateway.example.com/anthropic/v1/"
        auth = "bearer"
        api_key_env = "CORPORATE_CLAUDE_TOKEN"
        default_model = "claude-custom"
        "#,
    )
    .expect("write config");

    crate::env::set_var("JCODE_ANTHROPIC_HEADERS", r#"{"stale":"yes"}"#);
    apply_named_provider_profile_env("corporate-claude").expect("apply Anthropic profile");
    assert!(jcode_env::var_os("JCODE_ANTHROPIC_HEADERS").is_none());

    crate::config::Config::invalidate_cache();
}

#[test]
fn merged_random_header_candidates_apply_case_insensitive_precedence() {
    let mut global = crate::config::ProviderConfig::default();
    global.random_headers.insert(
        "x-gateway-user-id".to_string(),
        vec!["gw-a".to_string(), "gw-b".to_string()],
    );
    global
        .random_headers
        .insert("x-route".to_string(), vec!["openai".to_string()]);

    let mut profile = crate::config::NamedProviderConfig::default();
    profile.random_headers.insert(
        "X-GATEWAY-USER-ID".to_string(),
        vec!["gw-c".to_string(), "gw-d".to_string()],
    );

    let merged = merged_provider_random_header_candidates(&global, Some(&profile));
    let gateway = merged
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("x-gateway-user-id"))
        .map(|(_, values)| values.as_slice())
        .expect("gateway entry");
    assert_eq!(gateway, &["gw-c".to_string(), "gw-d".to_string()][..]);
    let gateway_count = merged
        .keys()
        .filter(|name| name.eq_ignore_ascii_case("x-gateway-user-id"))
        .count();
    assert_eq!(gateway_count, 1);
    assert_eq!(
        merged.get("x-route").map(|values| values.as_slice()),
        Some(&["openai".to_string()][..])
    );

    let merged = merged_provider_random_header_candidates(&global, None);
    assert_eq!(
        merged
            .get("x-gateway-user-id")
            .map(|values| values.as_slice()),
        Some(&["gw-a".to_string(), "gw-b".to_string()][..])
    );
}

#[test]
fn merged_random_header_candidates_drop_blank_names_and_empty_values() {
    let mut global = crate::config::ProviderConfig::default();
    global
        .random_headers
        .insert("  ".to_string(), vec!["x".to_string()]);
    global.random_headers.insert(
        "empty-list".to_string(),
        vec!["  ".to_string(), String::new()],
    );
    global
        .random_headers
        .insert("ok".to_string(), vec![" keep ".to_string(), "".to_string()]);
    let merged = merged_provider_random_header_candidates(&global, None);
    assert_eq!(merged.len(), 1);
    assert_eq!(
        merged.get("ok").map(|values| values.as_slice()),
        Some(&["keep".to_string()][..])
    );
}

#[test]
fn resolved_random_header_candidates_label_errors_by_source() {
    let global = crate::config::ProviderConfig::default();
    let mut profile = crate::config::NamedProviderConfig::default();
    profile
        .random_headers
        .insert("bad header".to_string(), vec!["x".to_string()]);
    let error = resolved_provider_random_header_candidates(&global, Some(&profile), "acme")
        .expect_err("invalid name must error");
    assert!(format!("{error:#}").contains("acme has invalid random header overrides"));

    let mut profile = crate::config::NamedProviderConfig::default();
    profile
        .random_headers
        .insert("x-ok".to_string(), vec!["bad\nvalue".to_string()]);
    let error = resolved_provider_random_header_candidates(&global, Some(&profile), "[provider]")
        .expect_err("invalid value must error");
    assert!(format!("{error:#}").contains("[provider] has invalid random header overrides"));
}

#[test]
fn resolved_random_header_candidates_read_one_value_per_file_line() {
    let _lock = crate::storage::lock_test_env();
    let temp = tempfile::tempdir().expect("temp home");
    let _home = EnvGuard::save(&["JCODE_HOME"]);
    crate::env::set_var("JCODE_HOME", temp.path());
    let config_dir = crate::config::Config::path()
        .and_then(|path| path.parent().map(std::path::Path::to_path_buf))
        .expect("config directory");
    std::fs::create_dir_all(&config_dir).expect("create config directory");
    std::fs::write(config_dir.join("users.txt"), "user-a\n\n user-b \r\n")
        .expect("write user list");

    let mut global = crate::config::ProviderConfig::default();
    global.random_headers.insert(
        "x-tenant-id".to_string(),
        vec!["global-a".to_string(), "global-b".to_string()],
    );
    let mut profile = crate::config::NamedProviderConfig::default();
    profile
        .random_header_files
        .insert("X-TENANT-ID".to_string(), "users.txt".to_string());
    let resolved = resolved_provider_random_header_candidates(
        &global,
        Some(&profile),
        "providers.llmg-coding",
    )
    .expect("resolve file-backed candidates");
    assert_eq!(
        resolved.get("X-TENANT-ID").map(|values| values.as_slice()),
        Some(&["user-a".to_string(), "user-b".to_string()][..])
    );

    profile
        .random_headers
        .insert("x-tenant-id".to_string(), vec!["inline-value".to_string()]);
    let error = resolved_provider_random_header_candidates(
        &global,
        Some(&profile),
        "providers.llmg-coding",
    )
    .expect_err("same-layer list and file source must be rejected");
    assert!(format!("{error:#}").contains("both random_headers and random_header_files"));
}

#[test]
fn effective_random_header_overrides_replace_static_entries() {
    let mut static_overrides = reqwest::header::HeaderMap::new();
    static_overrides.insert(
        reqwest::header::HeaderName::from_static("x-tenant-id"),
        reqwest::header::HeaderValue::from_static("static"),
    );
    static_overrides.insert(
        reqwest::header::HeaderName::from_static("x-keep"),
        reqwest::header::HeaderValue::from_static("kept"),
    );
    let mut candidates = std::collections::BTreeMap::new();
    candidates.insert(
        "x-tenant-id".to_string(),
        vec!["tenant-a".to_string(), "tenant-b".to_string()],
    );
    let mut rotation = RandomHeaderRotation::new(1);
    for _ in 0..60 {
        let effective =
            effective_provider_http_header_overrides(&static_overrides, &candidates, &mut rotation);
        let value = effective.get("x-tenant-id").unwrap().to_str().unwrap();
        assert!(value == "tenant-a" || value == "tenant-b");
        assert_eq!(effective.get("x-keep").unwrap(), "kept");
    }
    assert!(!rotation.current.is_empty());
}

#[test]
fn random_header_rotation_holds_distinct_picks_per_header_name() {
    // Two header names with disjoint candidate lists over a window of 3:
    // each name must hold ITS OWN candidate, never the other name's value.
    let static_overrides = reqwest::header::HeaderMap::new();
    let mut candidates_map = std::collections::BTreeMap::new();
    candidates_map.insert("x-a".to_string(), vec!["a1".to_string(), "a2".to_string()]);
    candidates_map.insert("x-b".to_string(), vec!["b1".to_string(), "b2".to_string()]);
    let mut rotation = RandomHeaderRotation::new(3);
    for _ in 0..6 {
        let effective = effective_provider_http_header_overrides(
            &static_overrides,
            &candidates_map,
            &mut rotation,
        );
        let a = effective.get("x-a").unwrap().to_str().unwrap();
        let b = effective.get("x-b").unwrap().to_str().unwrap();
        assert!(a == "a1" || a == "a2", "x-a pick outside its list: {a}");
        assert!(b == "b1" || b == "b2", "x-b pick outside its list: {b}");
    }
    // Within one window both names hold a stable per-name pick.
    let first =
        effective_provider_http_header_overrides(&static_overrides, &candidates_map, &mut rotation);
    let second =
        effective_provider_http_header_overrides(&static_overrides, &candidates_map, &mut rotation);
    assert_eq!(
        first.get("x-a").unwrap(),
        second.get("x-a").unwrap(),
        "window holds the per-name pick"
    );
    assert_eq!(
        first.get("x-b").unwrap(),
        second.get("x-b").unwrap(),
        "window holds the per-name pick"
    );
}

#[test]
fn random_header_rotation_window_holds_and_re_picks() {
    let static_overrides = reqwest::header::HeaderMap::new();
    let mut candidates_map = std::collections::BTreeMap::new();
    candidates_map.insert(
        "x-tenant-id".to_string(),
        vec![
            "tenant-a".to_string(),
            "tenant-b".to_string(),
            "tenant-c".to_string(),
            "tenant-d".to_string(),
        ],
    );
    let mut rotation = RandomHeaderRotation::new(3);
    let picks: Vec<String> = (0..30)
        .map(|_| {
            effective_provider_http_header_overrides(
                &static_overrides,
                &candidates_map,
                &mut rotation,
            )
            .get("x-tenant-id")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string()
        })
        .collect();
    for block in picks.chunks(3) {
        assert!(
            block.windows(2).all(|pair| pair[0] == pair[1]),
            "pick must hold within the window: {picks:?}"
        );
    }
    assert!(
        picks.iter().any(|value| *value != picks[0]),
        "window boundary must re-pick: {picks:?}"
    );

    // 0 disables: effective overrides return the static map untouched.
    let mut disabled = RandomHeaderRotation::new(0);
    let effective =
        effective_provider_http_header_overrides(&static_overrides, &candidates_map, &mut disabled);
    assert!(effective.get("x-tenant-id").is_none());
}

#[test]
fn effective_random_header_rotation_prefers_profile_when_set() {
    let global = crate::config::ProviderConfig {
        random_headers_rotation_requests: 2,
        ..Default::default()
    };
    let mut profile = crate::config::NamedProviderConfig::default();
    assert_eq!(
        effective_random_headers_rotation_requests(&global, Some(&profile)),
        2
    );
    profile.random_headers_rotation_requests = Some(5);
    assert_eq!(
        effective_random_headers_rotation_requests(&global, Some(&profile)),
        5
    );
    profile.random_headers_rotation_requests = Some(0);
    assert_eq!(
        effective_random_headers_rotation_requests(&global, Some(&profile)),
        0
    );
}

#[test]
fn anthropic_bridge_serializes_random_headers_and_rotation_env() {
    let _lock = crate::storage::lock_test_env();
    let _guard = EnvGuard::save(&[
        "JCODE_HOME",
        "JCODE_NAMED_PROVIDER_PROFILE",
        "JCODE_ANTHROPIC_API_BASE",
        "JCODE_ANTHROPIC_API_KEY_NAME",
        "JCODE_ANTHROPIC_AUTH",
        "JCODE_ANTHROPIC_AUTH_HEADER",
        "JCODE_ANTHROPIC_HEADERS",
        "JCODE_ANTHROPIC_RANDOM_HEADERS",
        "JCODE_ANTHROPIC_RANDOM_HEADERS_ROTATION",
        "JCODE_ANTHROPIC_MODEL",
        "JCODE_RUNTIME_PROVIDER",
    ]);
    let temp = tempfile::tempdir().expect("tempdir");
    crate::env::set_var("JCODE_HOME", temp.path());
    crate::config::Config::invalidate_cache();

    let config_path = crate::config::Config::path().expect("config path");
    std::fs::create_dir_all(config_path.parent().expect("config parent"))
        .expect("create config dir");
    std::fs::write(
        &config_path,
        r#"
        [provider]
        random_headers_rotation_requests = 2

        [provider.random_headers]
        x-gateway-user-id = ["gw-a", "gw-b"]

        [providers.corporate-claude]
        type = "anthropic-compatible"
        base_url = "https://gateway.example.com/anthropic/v1/"
        auth = "bearer"
        api_key_env = "CORPORATE_CLAUDE_TOKEN"
        random_headers_rotation_requests = 10

        [providers.corporate-claude.random_headers]
        x-gateway-user-id = ["gw-c", "gw-d"]
        "#,
    )
    .expect("write config");

    apply_named_provider_profile_env("corporate-claude").expect("apply Anthropic profile");

    let candidates: std::collections::BTreeMap<String, Vec<String>> = serde_json::from_str(
        &jcode_env::var("JCODE_ANTHROPIC_RANDOM_HEADERS").expect("random headers env"),
    )
    .expect("random headers JSON");
    assert_eq!(
        candidates
            .get("x-gateway-user-id")
            .map(|values| values.as_slice()),
        Some(&["gw-c".to_string(), "gw-d".to_string()][..])
    );
    assert_eq!(
        jcode_env::var("JCODE_ANTHROPIC_RANDOM_HEADERS_ROTATION").as_deref(),
        Ok("10")
    );

    crate::config::Config::invalidate_cache();
}

#[test]
fn anthropic_bridge_removes_random_headers_env_when_empty() {
    let _lock = crate::storage::lock_test_env();
    let _guard = EnvGuard::save(&[
        "JCODE_HOME",
        "JCODE_NAMED_PROVIDER_PROFILE",
        "JCODE_ANTHROPIC_API_BASE",
        "JCODE_ANTHROPIC_API_KEY_NAME",
        "JCODE_ANTHROPIC_AUTH",
        "JCODE_ANTHROPIC_AUTH_HEADER",
        "JCODE_ANTHROPIC_HEADERS",
        "JCODE_ANTHROPIC_RANDOM_HEADERS",
        "JCODE_ANTHROPIC_RANDOM_HEADERS_ROTATION",
        "JCODE_ANTHROPIC_MODEL",
        "JCODE_RUNTIME_PROVIDER",
    ]);
    let temp = tempfile::tempdir().expect("tempdir");
    crate::env::set_var("JCODE_HOME", temp.path());
    crate::config::Config::invalidate_cache();

    let config_path = crate::config::Config::path().expect("config path");
    std::fs::create_dir_all(config_path.parent().expect("config parent"))
        .expect("create config dir");
    std::fs::write(
        &config_path,
        r#"
        [providers.corporate-claude]
        type = "anthropic-compatible"
        base_url = "https://gateway.example.com/anthropic/v1/"
        auth = "bearer"
        api_key_env = "CORPORATE_CLAUDE_TOKEN"
        "#,
    )
    .expect("write config");

    crate::env::set_var("JCODE_ANTHROPIC_RANDOM_HEADERS", r#"{"stale":["yes"]}"#);
    crate::env::set_var("JCODE_ANTHROPIC_RANDOM_HEADERS_ROTATION", "7");
    apply_named_provider_profile_env("corporate-claude").expect("apply Anthropic profile");
    assert!(jcode_env::var_os("JCODE_ANTHROPIC_RANDOM_HEADERS").is_none());
    assert!(jcode_env::var_os("JCODE_ANTHROPIC_RANDOM_HEADERS_ROTATION").is_none());

    crate::config::Config::invalidate_cache();
}

#[test]
fn random_header_rotation_switches_to_distinct_candidate_at_boundary() {
    let empty = reqwest::header::HeaderMap::new();
    let candidates = std::collections::BTreeMap::from([(
        "x-tenant".to_string(),
        vec!["a".to_string(), "b".to_string()],
    )]);

    let mut every_three = RandomHeaderRotation::new(3);
    let picks: Vec<String> = (0..12)
        .map(|_| {
            effective_provider_http_header_overrides(&empty, &candidates, &mut every_three)
                .get("x-tenant")
                .unwrap()
                .to_str()
                .unwrap()
                .to_string()
        })
        .collect();
    for block in picks.chunks(3) {
        assert!(
            block.windows(2).all(|pair| pair[0] == pair[1]),
            "value must stay constant within the 3-request window: {picks:?}"
        );
    }
    for pair in picks.chunks(3).collect::<Vec<_>>().windows(2) {
        assert_ne!(
            pair[0][0], pair[1][0],
            "value must switch to a distinct candidate at each boundary: {picks:?}"
        );
    }

    let mut every_one = RandomHeaderRotation::new(1);
    let alternating: Vec<String> = (0..8)
        .map(|_| {
            effective_provider_http_header_overrides(&empty, &candidates, &mut every_one)
                .get("x-tenant")
                .unwrap()
                .to_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert!(
        alternating.windows(2).all(|pair| pair[0] != pair[1]),
        "every=1 must switch on every request when multiple candidates exist: {alternating:?}"
    );

    let single =
        std::collections::BTreeMap::from([("x-tenant".to_string(), vec!["only".to_string()])]);
    let mut single_rot = RandomHeaderRotation::new(1);
    assert_eq!(
        effective_provider_http_header_overrides(&empty, &single, &mut single_rot)
            .get("x-tenant")
            .unwrap()
            .to_str()
            .unwrap(),
        "only"
    );
    assert_eq!(
        effective_provider_http_header_overrides(&empty, &single, &mut single_rot)
            .get("x-tenant")
            .unwrap()
            .to_str()
            .unwrap(),
        "only"
    );
}

#[test]
fn shared_random_header_rotation_shares_per_profile_and_isolates_distinct_profiles() {
    reset_shared_random_header_rotations_for_tests();
    let candidates = std::collections::BTreeMap::from([(
        "x-tenant".to_string(),
        vec!["a".to_string(), "b".to_string()],
    )]);

    let main_rot =
        shared_random_header_rotation("openrouter:gw-a", "https://gw-a.example/v1", &candidates, 2);
    let swarm_rot =
        shared_random_header_rotation("openrouter:gw-a", "https://gw-a.example/v1", &candidates, 2);
    let other_rot =
        shared_random_header_rotation("openrouter:gw-b", "https://gw-b.example/v1", &candidates, 2);

    assert!(std::sync::Arc::ptr_eq(&main_rot, &swarm_rot));
    assert!(!std::sync::Arc::ptr_eq(&main_rot, &other_rot));

    let empty = reqwest::header::HeaderMap::new();
    let r1 = effective_provider_http_header_overrides(
        &empty,
        &candidates,
        &mut main_rot.lock().unwrap(),
    )
    .get("x-tenant")
    .unwrap()
    .to_str()
    .unwrap()
    .to_string();
    let r2 = effective_provider_http_header_overrides(
        &empty,
        &candidates,
        &mut swarm_rot.lock().unwrap(),
    )
    .get("x-tenant")
    .unwrap()
    .to_str()
    .unwrap()
    .to_string();
    let r3 = effective_provider_http_header_overrides(
        &empty,
        &candidates,
        &mut main_rot.lock().unwrap(),
    )
    .get("x-tenant")
    .unwrap()
    .to_str()
    .unwrap()
    .to_string();

    assert_eq!(r1, r2, "main and swarm share requests 1..=2 of the window");
    assert_ne!(
        r2, r3,
        "request 3 across main+swarm must rotate to the other candidate"
    );
}

/// A rejected Anthropic profile switch must leave the environment untouched.
/// Validation used to run after the profile name, endpoint, key source and
/// headers were already applied, so a missing `random_header_files` file left
/// the rejected profile's endpoint and credentials active for later provider
/// construction. Every fallible input is now resolved before the first env
/// mutation.
#[test]
fn anthropic_profile_switch_failure_leaves_env_untouched() {
    let _lock = crate::storage::lock_test_env();
    let _guard = EnvGuard::save(&[
        "JCODE_HOME",
        "JCODE_NAMED_PROVIDER_PROFILE",
        "JCODE_ANTHROPIC_API_BASE",
        "JCODE_ANTHROPIC_API_KEY_NAME",
        "JCODE_ANTHROPIC_ENV_FILE",
        "JCODE_ANTHROPIC_AUTH",
        "JCODE_ANTHROPIC_AUTH_HEADER",
        "JCODE_ANTHROPIC_HEADERS",
        "JCODE_ANTHROPIC_RANDOM_HEADERS",
        "JCODE_ANTHROPIC_RANDOM_HEADERS_ROTATION",
        "JCODE_ANTHROPIC_MODEL",
        "JCODE_RUNTIME_PROVIDER",
    ]);
    let temp = tempfile::tempdir().expect("tempdir");
    crate::env::set_var("JCODE_HOME", temp.path());
    crate::config::Config::invalidate_cache();

    let config_path = crate::config::Config::path().expect("config path");
    std::fs::create_dir_all(config_path.parent().expect("config parent"))
        .expect("create config dir");
    std::fs::write(
        &config_path,
        r#"
        [providers.broken-claude]
        type = "anthropic-compatible"
        base_url = "https://broken.example.com/v1/"
        auth = "header"
        api_key_env = "BROKEN_CLAUDE_TOKEN"
        default_model = "claude-custom"

        [providers.broken-claude.random_header_files]
        x-file-user-id = "missing-candidates.txt"
        "#,
    )
    .expect("write config");

    let error = apply_named_provider_profile_env("broken-claude")
        .expect_err("missing random_header_files file must reject the switch");
    assert!(error.to_string().contains("could not be read"), "{error}");
    for key in [
        "JCODE_NAMED_PROVIDER_PROFILE",
        "JCODE_ANTHROPIC_API_BASE",
        "JCODE_ANTHROPIC_API_KEY_NAME",
        "JCODE_ANTHROPIC_AUTH",
        "JCODE_ANTHROPIC_AUTH_HEADER",
        "JCODE_ANTHROPIC_HEADERS",
        "JCODE_ANTHROPIC_RANDOM_HEADERS",
        "JCODE_ANTHROPIC_RANDOM_HEADERS_ROTATION",
        "JCODE_ANTHROPIC_MODEL",
        "JCODE_RUNTIME_PROVIDER",
    ] {
        assert!(
            jcode_env::var_os(key).is_none(),
            "rejected switch must not leave '{key}' set for later provider construction"
        );
    }

    crate::config::Config::invalidate_cache();
}
