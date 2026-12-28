use super::{Config, SwarmSpawnMode, config_env_fingerprint, restore_env_var};

#[test]
fn swarm_stall_watchdog_defaults_and_parses() {
    let defaults = Config::default().agents;
    assert_eq!(defaults.swarm_stall_after_secs, 600);
    assert!(!defaults.swarm_stall_nudge);

    let cfg: Config =
        toml::from_str("[agents]\nswarm_stall_after_secs = 0\nswarm_stall_nudge = true\n")
            .expect("stall watchdog settings should parse");
    assert_eq!(cfg.agents.swarm_stall_after_secs, 0);
    assert!(cfg.agents.swarm_stall_nudge);
}

#[test]
fn swarm_max_concurrent_agents_defaults_to_safe_live_worker_budget() {
    // Keep enough parallelism for deep fan-out without allowing recursive ad hoc
    // spawns to grow until the 1000-member hard cap exhausts machine memory.
    assert_eq!(Config::default().agents.swarm_max_concurrent_agents, 32);
}

#[test]
fn swarm_max_concurrent_agents_parses_and_allows_zero_for_unbounded() {
    let cfg: Config = toml::from_str("[agents]\nswarm_max_concurrent_agents = 64\n")
        .expect("swarm_max_concurrent_agents should parse");
    assert_eq!(cfg.agents.swarm_max_concurrent_agents, 64);

    let cfg: Config = toml::from_str("[agents]\nswarm_max_concurrent_agents = 0\n")
        .expect("zero should parse (disables the configurable live-agent guard)");
    assert_eq!(cfg.agents.swarm_max_concurrent_agents, 0);
}

#[test]
fn swarm_spawn_mode_parses_supported_values() {
    let cfg: Config = toml::from_str("[agents]\nswarm_spawn_mode = \"headless\"\n")
        .expect("headless swarm_spawn_mode should parse");
    assert_eq!(cfg.agents.swarm_spawn_mode, SwarmSpawnMode::Headless);

    let cfg: Config = toml::from_str("[agents]\nswarm_spawn_mode = \"auto\"\n")
        .expect("auto swarm_spawn_mode should parse");
    assert_eq!(cfg.agents.swarm_spawn_mode, SwarmSpawnMode::Auto);

    let cfg: Config = toml::from_str("[agents]\nswarm_spawn_mode = \"visible\"\n")
        .expect("visible swarm_spawn_mode should parse");
    assert_eq!(cfg.agents.swarm_spawn_mode, SwarmSpawnMode::Visible);
}

#[test]
fn retired_swarm_strip_settings_are_ignored() {
    for layout in ["vertical", "horizontal", "obsolete"] {
        let cfg: Config = toml::from_str(&format!(
            "[agents]\nswarm_strip_layout = {layout:?}\nswarm_gallery_max_pct = 40\nswarm_spawn_mode = \"headless\"\n"
        ))
        .expect("retired swarm settings should be ignored in existing configs");
        assert_eq!(cfg.agents.swarm_spawn_mode, SwarmSpawnMode::Headless);

        let serialized = toml::to_string(&cfg).expect("config should serialize");
        assert!(!serialized.contains("swarm_strip_layout"));
        assert!(!serialized.contains("swarm_gallery_max_pct"));
    }
}

#[test]
fn swarm_spawn_mode_rejects_invalid_values() {
    let result = toml::from_str::<Config>("[agents]\nswarm_spawn_mode = \"background\"\n");
    assert!(result.is_err());
}

#[test]
fn swarm_spawn_mode_as_str_round_trips() {
    for mode in [
        SwarmSpawnMode::Visible,
        SwarmSpawnMode::Headless,
        SwarmSpawnMode::Auto,
    ] {
        assert_eq!(SwarmSpawnMode::parse(mode.as_str()), Some(mode));
    }
}

#[test]
fn test_env_override_swarm_spawn_mode() {
    let _guard = crate::storage::lock_test_env();
    let prev = jcode_env::var_os("JCODE_SWARM_SPAWN_MODE");
    crate::env::set_var("JCODE_SWARM_SPAWN_MODE", "headless");

    let mut cfg = Config::default();
    cfg.apply_env_overrides();

    assert_eq!(cfg.agents.swarm_spawn_mode, SwarmSpawnMode::Headless);

    restore_env_var("JCODE_SWARM_SPAWN_MODE", prev);
}

#[test]
fn test_env_override_swarm_model() {
    let _guard = crate::storage::lock_test_env();
    let prev = jcode_env::var_os("JCODE_SWARM_MODEL");
    crate::env::set_var("JCODE_SWARM_MODEL", "claude-opus-4-6");

    let mut cfg = Config::default();
    cfg.apply_env_overrides();

    assert_eq!(cfg.agents.swarm_model.as_deref(), Some("claude-opus-4-6"));

    // Empty value clears the override back to "inherit".
    crate::env::set_var("JCODE_SWARM_MODEL", "  ");
    let mut cfg = Config::default();
    cfg.agents.swarm_model = Some("preset".to_string());
    cfg.apply_env_overrides();
    assert_eq!(cfg.agents.swarm_model, None);

    restore_env_var("JCODE_SWARM_MODEL", prev);
}

#[test]
fn swarm_model_selection_defaults_off_even_with_an_allowlist() {
    let agents = Config::default().agents;
    assert!(!agents.swarm_model_selection);
    assert!(agents.swarm_model_allowlist.is_empty());
    assert!(agents.validate_swarm_model_request(None).is_ok());
    for model in [
        "inherit",
        "coordinator",
        "",
        "  ",
        "claude-api:claude-opus-4-8",
    ] {
        assert!(agents.validate_swarm_model_request(Some(model)).is_err());
    }
    let cfg: Config =
        toml::from_str("[agents]\nswarm_model_allowlist = [\"claude-api:claude-opus-4-8\"]\n")
            .unwrap();
    assert!(
        cfg.agents
            .validate_swarm_model_request(Some("claude-api:claude-opus-4-8"))
            .is_err()
    );
}

#[test]
fn swarm_model_selection_requires_opt_in_and_exact_route_match() {
    let cfg: Config = toml::from_str(
        "[agents]\nswarm_model_selection = true\nswarm_model_allowlist = [\"claude:claude-opus-4-8\"]\n"
    ).unwrap();
    assert!(cfg.agents.validate_swarm_model_request(None).is_ok());
    assert!(
        cfg.agents
            .validate_swarm_model_request(Some("claude:claude-opus-4-8"))
            .is_ok()
    );
    for model in [
        "claude-api:claude-opus-4-8",
        "claude-opus-4-8",
        "Claude:claude-opus-4-8",
        "claude:claude-opus-4-8 ",
        "inherit",
        "",
        "  ",
    ] {
        assert!(
            cfg.agents
                .validate_swarm_model_request(Some(model))
                .is_err(),
            "{model:?}"
        );
    }
    let cfg: Config = toml::from_str("[agents]\nswarm_model_selection = true\n").unwrap();
    assert!(
        cfg.agents
            .validate_swarm_model_request(Some("claude:claude-opus-4-8"))
            .is_err()
    );
}

#[test]
fn swarm_effort_parses_from_toml_and_env_override() {
    let _guard = crate::storage::lock_test_env();
    let prev = jcode_env::var_os("JCODE_SWARM_EFFORT");
    restore_env_var("JCODE_SWARM_EFFORT", None);

    // Public config-file interface (#1165).
    let cfg: Config =
        toml::from_str("[agents]\nswarm_model = \"claude-opus-5\"\nswarm_effort = \"medium\"\n")
            .expect("config with swarm_effort parses");
    assert_eq!(cfg.agents.swarm_effort.as_deref(), Some("medium"));
    assert_eq!(Config::default().agents.swarm_effort, None);

    crate::env::set_var("JCODE_SWARM_EFFORT", "low");
    let mut cfg = Config::default();
    cfg.apply_env_overrides();
    assert_eq!(cfg.agents.swarm_effort.as_deref(), Some("low"));

    crate::env::set_var("JCODE_SWARM_EFFORT", " ");
    let mut cfg = Config::default();
    cfg.agents.swarm_effort = Some("preset".to_string());
    cfg.apply_env_overrides();
    assert_eq!(cfg.agents.swarm_effort, None);

    restore_env_var("JCODE_SWARM_EFFORT", prev);
}

#[test]
fn migrate_legacy_swarm_spawn_mode_flips_visible_to_inline_once() {
    let _guard = crate::storage::lock_test_env();
    let prev_home = jcode_env::var_os("JCODE_HOME");
    let dir = tempfile::TempDir::new().expect("tempdir");
    crate::env::set_var("JCODE_HOME", dir.path());

    let config_path = dir.path().join("config.toml");
    let original = "[display]\ncentered = true\n\n[agents]\nswarm_spawn_mode = \"visible\"\nswarm_max_concurrent_agents = 32\n";
    std::fs::write(&config_path, original).expect("write config");

    assert!(
        Config::migrate_legacy_swarm_spawn_mode_once(),
        "migration should rewrite a legacy visible spawn mode"
    );
    let migrated = std::fs::read_to_string(&config_path).expect("read config");
    assert!(
        migrated.contains("swarm_spawn_mode = \"inline\""),
        "spawn mode should be flipped to inline: {migrated}"
    );
    // The rest of the file is untouched.
    assert!(migrated.contains("centered = true"));
    assert!(migrated.contains("swarm_max_concurrent_agents = 32"));
    let parsed: Config = toml::from_str(&migrated).expect("migrated config parses");
    assert_eq!(parsed.agents.swarm_spawn_mode, SwarmSpawnMode::Inline);

    // Marker written: a later explicit "visible" survives future launches.
    std::fs::write(&config_path, "[agents]\nswarm_spawn_mode = \"visible\"\n")
        .expect("write config");
    assert!(
        !Config::migrate_legacy_swarm_spawn_mode_once(),
        "migration must run at most once"
    );
    let content = std::fs::read_to_string(&config_path).expect("read config");
    assert!(content.contains("swarm_spawn_mode = \"visible\""));

    restore_env_var("JCODE_HOME", prev_home);
}

#[test]
fn migrate_legacy_swarm_spawn_mode_noops_without_visible_value() {
    let _guard = crate::storage::lock_test_env();
    let prev_home = jcode_env::var_os("JCODE_HOME");
    let dir = tempfile::TempDir::new().expect("tempdir");
    crate::env::set_var("JCODE_HOME", dir.path());

    // No config file at all: no migration, but the marker is written.
    assert!(!Config::migrate_legacy_swarm_spawn_mode_once());
    assert!(
        dir.path()
            .join("migrations")
            .join("swarm-spawn-mode-inline")
            .exists(),
        "marker should be written even when there is nothing to migrate"
    );

    // Explicit non-visible values are never rewritten (marker already set,
    // but check the matcher too with a fresh home).
    let dir2 = tempfile::TempDir::new().expect("tempdir");
    crate::env::set_var("JCODE_HOME", dir2.path());
    let config_path = dir2.path().join("config.toml");
    std::fs::write(&config_path, "[agents]\nswarm_spawn_mode = \"headless\"\n")
        .expect("write config");
    assert!(!Config::migrate_legacy_swarm_spawn_mode_once());
    let content = std::fs::read_to_string(&config_path).expect("read config");
    assert!(content.contains("swarm_spawn_mode = \"headless\""));

    restore_env_var("JCODE_HOME", prev_home);
}

#[test]
fn swarm_root_effort_config_defaults_and_validation() {
    let defaults = Config::default();
    assert_eq!(defaults.agents.root_effort_for_swarm(), "low");
    let cfg: Config =
        toml::from_str("[agents]\nswarm_root_effort = ' High '\nswarm_effort = 'medium'\n")
            .unwrap();
    assert_eq!(cfg.agents.root_effort_for_swarm(), "high");
    assert_eq!(cfg.agents.swarm_effort.as_deref(), Some("medium"));
    assert!(cfg.display_string().contains("Swarm root effort: high"));
    assert!(!cfg.display_string().contains("Deep swarm"));
    let serialized = toml::to_string(&cfg).unwrap();
    let round_trip: Config = toml::from_str(&serialized).unwrap();
    assert_eq!(round_trip.agents.root_effort_for_swarm(), "high");

    for level in ["none", "minimal", "low", "medium", "high", "xhigh", "max"] {
        let cfg: Config =
            toml::from_str(&format!("[agents]\nswarm_root_effort = '{level}'")).unwrap();
        assert_eq!(cfg.agents.root_effort_for_swarm(), level);
    }
    for invalid in ["", "swarm", "swarm-deep", "turbo"] {
        let cfg: Config = toml::from_str(&format!(
            "[agents]\nswarm_root_effort = '{invalid}'\nswarm_effort = 'low'"
        ))
        .unwrap();
        assert_eq!(cfg.agents.root_effort_for_swarm(), "low");
        assert_eq!(cfg.agents.swarm_effort.as_deref(), Some("low"));
    }
    // Legacy configs that still set the removed deep key keep parsing.
    let legacy: Config = toml::from_str("[agents]\nswarm_deep_root_effort = 'high'\n").unwrap();
    assert_eq!(legacy.agents.root_effort_for_swarm(), "low");
}

#[test]
fn swarm_root_effort_env_overrides_and_shared_resolution() {
    let _guard = crate::storage::lock_test_env();
    let key = "JCODE_SWARM_ROOT_EFFORT";
    let previous = jcode_env::var_os(key);
    let fingerprint = config_env_fingerprint();
    crate::env::set_var(key, "high");
    assert_ne!(config_env_fingerprint(), fingerprint);
    let mut cfg = Config::default();
    cfg.apply_env_overrides();
    assert_eq!(cfg.agents.root_effort_for_swarm(), "high");
    assert_eq!(crate::prompt::swarm_root_reasoning_effort("low"), None);
    assert_eq!(
        crate::prompt::swarm_root_reasoning_effort("swarm-deep"),
        None
    );
    crate::env::set_var(key, "none");
    assert_eq!(
        crate::prompt::swarm_root_reasoning_effort("swarm"),
        Some("none")
    );
    crate::env::set_var(key, " ");
    cfg.apply_env_overrides();
    assert_eq!(cfg.agents.swarm_root_effort, None);
    restore_env_var(key, previous);
}
