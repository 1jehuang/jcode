use super::{Config, restore_env_var};
use crate::config::{McpToolsMode, ToolConfig};

#[test]
fn tool_config_defaults_to_full_toolset() {
    let config = ToolConfig::default();
    let selection = config.selection();
    assert!(selection.allowed_tools.is_none());
    assert!(selection.disabled_tools.is_empty());
    assert_eq!(config.mcp_tools, McpToolsMode::Auto);
    assert_eq!(config.mcp_tools_token_threshold, 8_000);
}

#[test]
fn tool_config_mcp_exposure_env_overrides() {
    let _guard = crate::storage::lock_test_env();
    let previous_mode = jcode_env::var_os("JCODE_MCP_TOOLS");
    let previous_threshold = jcode_env::var_os("JCODE_MCP_TOOLS_TOKEN_THRESHOLD");
    crate::env::set_var("JCODE_MCP_TOOLS", "deferred");
    crate::env::set_var("JCODE_MCP_TOOLS_TOKEN_THRESHOLD", "4321");

    let mut config = Config::default();
    config.apply_env_overrides();

    assert_eq!(config.tools.mcp_tools, McpToolsMode::Deferred);
    assert_eq!(config.tools.mcp_tools_token_threshold, 4_321);
    restore_env_var("JCODE_MCP_TOOLS", previous_mode);
    restore_env_var("JCODE_MCP_TOOLS_TOKEN_THRESHOLD", previous_threshold);
}

#[test]
fn tool_config_auto_background_env_override_and_file_lookup() {
    let _guard = crate::storage::lock_test_env();
    let previous_timeout = jcode_env::var_os("JCODE_AUTO_BACKGROUND_TIMEOUT_MS");
    let previous_home = jcode_env::var_os("JCODE_HOME");
    let temp_home = tempfile::TempDir::new().expect("temp home");
    crate::env::set_var("JCODE_HOME", temp_home.path());
    crate::env::set_var("JCODE_AUTO_BACKGROUND_TIMEOUT_MS", "0");

    let mut config = Config::default();
    config.apply_env_overrides();
    assert_eq!(config.tools.auto_background_timeout_ms, 0);
    assert_eq!(Config::auto_background_timeout_ms_from_file(), None);

    crate::env::set_var("JCODE_AUTO_BACKGROUND_TIMEOUT_MS", "4500");
    config = Config::default();
    config.apply_env_overrides();
    assert_eq!(config.tools.auto_background_timeout_ms, 4_500);

    std::fs::write(
        temp_home.path().join("config.toml"),
        "[tools]\nauto_background_timeout_ms = 12000\n",
    )
    .expect("write config");
    assert_eq!(Config::auto_background_timeout_ms_from_file(), Some(12_000));

    restore_env_var("JCODE_AUTO_BACKGROUND_TIMEOUT_MS", previous_timeout);
    restore_env_var("JCODE_HOME", previous_home);
}

#[test]
fn tool_config_explicit_enabled_uses_allow_list() {
    let cfg = ToolConfig {
        enabled: vec!["gmail".to_string()],
        ..ToolConfig::default()
    };
    let selection = cfg.selection();
    let allowed = selection
        .allowed_tools
        .expect("explicit enabled is an allow-list");

    assert!(allowed.contains("gmail"));
    assert!(!selection.disabled_tools.contains("gmail"));
}

#[test]
fn tool_config_all_enabled_sentinel_keeps_unrestricted_toolset() {
    let cfg = ToolConfig {
        enabled: vec!["*".to_string()],
        ..ToolConfig::default()
    };
    let selection = cfg.selection();

    assert!(selection.allowed_tools.is_none());
    assert!(!selection.disabled_tools.contains("gmail"));
}

#[test]
fn tool_config_explicit_disabled_overrides_all_enabled_sentinel() {
    let cfg = ToolConfig {
        enabled: vec!["*".to_string()],
        disabled: vec!["gmail".to_string()],
        ..ToolConfig::default()
    };
    let selection = cfg.selection();

    assert!(selection.allowed_tools.is_none());
    assert!(selection.disabled_tools.contains("gmail"));
}

#[test]
fn tool_config_acp_profile_is_the_full_toolset() {
    // Configs written before ACP parity still say `tool_profile = "acp"`.
    // That name must not restrict tools: ACP clients get everything the TUI
    // gets (todo, bg, swarm, skill_manage, web search, memory, ...).
    for profile in ["acp", "ACP", "full", ""] {
        let cfg = ToolConfig {
            profile: profile.to_string(),
            ..ToolConfig::default()
        };
        let selection = cfg.selection();
        assert!(
            selection.allowed_tools.is_none(),
            "profile {profile:?} must not be an allow-list"
        );
        assert!(selection.disabled_tools.is_empty());
    }
}

#[test]
fn tool_config_acp_profile_still_honors_explicit_lists() {
    let cfg = ToolConfig {
        profile: "acp".to_string(),
        disabled: vec!["swarm".to_string()],
        ..ToolConfig::default()
    };
    let selection = cfg.selection();
    assert!(selection.allowed_tools.is_none());
    assert!(selection.disabled_tools.contains("swarm"));
}

#[test]
fn acp_config_defaults_to_standard_profile_and_full_tools() {
    let cfg = Config::default();
    assert_eq!(cfg.acp.profile, "standard");
    assert_eq!(cfg.acp.tool_profile, "full");
}

#[test]
fn tool_config_minimal_profile_allows_core_coding_tools() {
    let cfg = ToolConfig {
        profile: "minimal".to_string(),
        ..ToolConfig::default()
    };
    let allowed = cfg
        .allowed_tools()
        .expect("minimal profile is an allow-list");

    assert!(allowed.contains("bash"));
    assert!(allowed.contains("read"));
    assert!(allowed.contains("write"));
    assert!(allowed.contains("apply_patch"));
    assert!(allowed.contains("agentgrep"));
    assert!(!allowed.contains("browser"));
    assert!(allowed.contains("edit"));
    assert!(!allowed.contains("replace"));
    assert!(!allowed.contains("swarm"));
}

#[test]
fn tool_config_explicit_enabled_and_disabled_lists_compose() {
    let cfg = ToolConfig {
        enabled: vec![
            "shell".to_string(),
            "read_file".to_string(),
            "browser".to_string(),
        ],
        disabled: vec!["browser".to_string()],
        ..ToolConfig::default()
    };
    let selection = cfg.selection();
    let allowed = selection
        .allowed_tools
        .expect("explicit enabled is an allow-list");

    assert!(allowed.contains("bash"));
    assert!(allowed.contains("read"));
    assert!(!allowed.contains("shell"));
    assert!(!allowed.contains("read_file"));
    assert!(!allowed.contains("browser"));
    assert!(selection.disabled_tools.contains("browser"));
}

#[test]
fn tool_config_none_profile_disables_all_tools() {
    let cfg = ToolConfig {
        profile: "none".to_string(),
        ..ToolConfig::default()
    };
    assert!(
        cfg.allowed_tools()
            .expect("none profile is empty")
            .is_empty()
    );
}

#[test]
fn tool_config_disabled_only_keeps_full_profile_with_deny_list() {
    let cfg = ToolConfig {
        disabled: vec!["browser".to_string(), "swarm".to_string()],
        ..ToolConfig::default()
    };
    let selection = cfg.selection();

    assert!(selection.allowed_tools.is_none());
    assert!(selection.disabled_tools.contains("browser"));
    assert!(selection.disabled_tools.contains("swarm"));
    assert!(!selection.disabled_tools.contains("gmail"));
}

#[test]
fn tool_auto_background_timeout_configuration() {
    assert_eq!(ToolConfig::default().auto_background_timeout_ms, 3_000);
    for contents in ["", "[tools]\n"] {
        let config: Config = toml::from_str(contents).unwrap();
        assert_eq!(config.tools.auto_background_timeout_ms, 3_000);
    }
    for timeout in [0_u64, 1, 1250, 60_000, u64::MAX / 2] {
        let config: Config = toml::from_str(&format!(
            "[tools]\nauto_background_timeout_ms = {timeout}\n"
        ))
        .unwrap();
        assert_eq!(config.tools.auto_background_timeout_ms, timeout);
        let roundtrip: Config = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
        assert_eq!(roundtrip.tools.auto_background_timeout_ms, timeout);
    }
    for invalid in ["-1", "1.5", "\"3000\"", "true"] {
        assert!(
            toml::from_str::<Config>(&format!(
                "[tools]\nauto_background_timeout_ms = {invalid}\n"
            ))
            .is_err()
        );
    }
}

#[test]
fn browser_handoff_defaults_off_and_roundtrips() {
    for contents in ["", "[tools]\n"] {
        let config: Config = toml::from_str(contents).unwrap();
        assert!(!config.tools.browser_handoff);
    }
    for enabled in [false, true] {
        let config: Config =
            toml::from_str(&format!("[tools]\nbrowser_handoff = {enabled}\n")).unwrap();
        assert_eq!(config.tools.browser_handoff, enabled);
        let restored: Config = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
        assert_eq!(restored.tools.browser_handoff, enabled);
    }
}
