//! Purpose: Exercise remote gateway parser, status, configuration and revocation behavior.
//! Invariants: Fixtures restore isolated configuration and retain existing control assertions.
//! Outbound module/file tree:
//! crates/jcode-base/src/gateway/control_tests.rs
//! ├── crates/jcode-base/src/config.rs
//! ├── crates/jcode-base/src/env.rs
//! ├── crates/jcode-base/src/gateway/control.rs
//! ├── crates/jcode-base/src/gateway/registry.rs
//! ├── crates/jcode-base/src/storage.rs
//! ├── external: jcode-gateway-types [test]
//! ├── external: std [test]
//! └── external: tempfile [test]
use super::*;
use jcode_gateway_types::PairedDevice;
fn device(id: &str, name: &str) -> PairedDevice {
    PairedDevice {
        id: id.to_string(),
        name: name.to_string(),
        token_hash: "hash".to_string(),
        apns_token: None,
        paired_at: "2026-07-27".to_string(),
        last_seen: "2026-07-27".to_string(),
    }
}
fn registry(devices: Vec<PairedDevice>) -> DeviceRegistry {
    DeviceRegistry {
        devices,
        pending_codes: Vec::new(),
    }
}
#[test]
fn bare_remote_starts_cloud_activation() {
    assert_eq!(
        parse_remote_command("/remote"),
        Some(Ok(RemoteCommand::Cloud))
    );
    assert_eq!(
        parse_remote_command("  /remote  "),
        Some(Ok(RemoteCommand::Cloud))
    );
}
#[test]
fn subcommands_and_aliases_parse() {
    for (input, expected) in [
        ("/remote status", RemoteCommand::Status),
        ("/remote cloud", RemoteCommand::Cloud),
        ("/remote setup", RemoteCommand::Cloud),
        ("/remote local", RemoteCommand::Status),
        ("/remote on", RemoteCommand::On),
        ("/remote enable", RemoteCommand::On),
        ("/remote off", RemoteCommand::Off),
        ("/remote disable", RemoteCommand::Off),
        ("/remote pair", RemoteCommand::Pair),
        ("/remote help", RemoteCommand::Help),
        ("/remote ON", RemoteCommand::On),
    ] {
        assert_eq!(parse_remote_command(input), Some(Ok(expected)), "{input}");
    }
}
#[test]
fn revoke_captures_target_including_spaced_names() {
    assert_eq!(
        parse_remote_command("/remote revoke phone-1"),
        Some(Ok(RemoteCommand::Revoke("phone-1".to_string())))
    );
    assert_eq!(
        parse_remote_command("/remote unpair my phone"),
        Some(Ok(RemoteCommand::Revoke("my phone".to_string())))
    );
}
#[test]
fn revoke_without_target_is_an_error() {
    assert!(
        matches!(parse_remote_command("/remote revoke"), Some(Err(msg)) if msg.contains("Usage"))
    );
}
#[test]
fn unknown_subcommand_and_stray_args_are_errors() {
    assert!(matches!(parse_remote_command("/remote wat"), Some(Err(_))));
    assert!(matches!(
        parse_remote_command("/remote on now"),
        Some(Err(_))
    ));
}
#[test]
fn unrelated_commands_are_not_claimed() {
    for input in ["/remote-release", "/remotely", "/resume", "hello"] {
        assert_eq!(parse_remote_command(input), None);
    }
}
#[test]
fn status_markdown_guides_setup_when_off() {
    let md = RemoteStatus::from_parts(false, 7643, "127.0.0.1", registry(vec![])).to_markdown();
    assert!(md.contains("Gateway: **off**"));
    assert!(md.contains("/remote on"));
    assert!(!md.contains("Dial from another machine"));
}
#[test]
fn status_markdown_shows_dial_address_and_devices_when_on() {
    let md = RemoteStatus::from_parts(
        true,
        7643,
        "127.0.0.1",
        registry(vec![device("phone-1", "my phone")]),
    )
    .to_markdown();
    assert!(md.contains("Gateway: **on**"));
    assert!(md.contains("`127.0.0.1:7643`"));
    assert!(md.contains("my phone"));
    assert!(
        !md.contains("/remote pair\n"),
        "should not nag when a device exists"
    );
}
#[test]
fn wildcard_bind_warns_about_exposure() {
    assert!(
        RemoteStatus::from_parts(true, 7643, "0.0.0.0", registry(vec![]))
            .to_markdown()
            .contains("trusted network")
    );
    assert!(
        !RemoteStatus::from_parts(true, 7643, "127.0.0.1", registry(vec![]))
            .to_markdown()
            .contains("trusted network")
    );
}
#[test]
fn explicit_bind_address_is_used_verbatim_as_dial_host() {
    let status = RemoteStatus::from_parts(true, 7643, "100.64.1.5", registry(vec![]));
    assert_eq!(status.dial_address(), "100.64.1.5:7643");
    assert!(!status.host_unknown);
}
#[test]
fn wildcard_bind_flags_unknown_reachable_host() {
    assert!(is_wildcard_bind("0.0.0.0"));
    assert!(is_wildcard_bind("::"));
    assert!(!is_wildcard_bind("127.0.0.1"));
}
#[test]
fn spaced_code_groups_six_digits() {
    let invite = PairingInvite {
        code: "082641".to_string(),
        dial_address: "host:7643".to_string(),
        uri: String::new(),
        gateway_enabled: true,
    };
    assert_eq!(invite.spaced_code(), "082 641");
}
fn lock_env() -> std::sync::MutexGuard<'static, ()> {
    crate::storage::lock_test_env()
}
struct HomeGuard {
    previous: Option<std::ffi::OsString>,
    _temp: tempfile::TempDir,
}
impl HomeGuard {
    fn new(config_body: &str) -> Self {
        let temp = tempfile::tempdir().expect("temp dir");
        std::fs::write(temp.path().join("config.toml"), config_body).expect("write config");
        let previous = std::env::var_os("JCODE_HOME");
        crate::env::set_var("JCODE_HOME", temp.path());
        crate::config::Config::invalidate_cache();
        Self {
            previous,
            _temp: temp,
        }
    }
    fn config_text(&self) -> String {
        std::fs::read_to_string(self._temp.path().join("config.toml")).expect("read config")
    }
}
impl Drop for HomeGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(prev) => crate::env::set_var("JCODE_HOME", prev),
            None => crate::env::remove_var("JCODE_HOME"),
        }
        crate::config::Config::invalidate_cache();
    }
}
#[test]
fn enabling_the_gateway_preserves_unrelated_config() {
    let _lock = lock_env();
    let home = HomeGuard::new(
        "[gateway]\nenabled = false\nport = 7643\nbind_addr = \"0.0.0.0\"\n\n[compaction]\nlookahead_turns = 9\n",
    );
    assert_eq!(
        set_gateway_enabled(true).expect("enable"),
        ToggleOutcome::Changed { enabled: true }
    );
    let written = home.config_text();
    assert!(written.contains("enabled = true"), "{written}");
    let reloaded = crate::config::Config::load();
    assert!(reloaded.gateway.enabled);
    assert_eq!(reloaded.gateway.port, 7643);
    assert_eq!(
        reloaded.compaction.lookahead_turns, 9,
        "unrelated config must survive the rewrite: {written}"
    );
}
#[test]
fn toggling_to_the_current_value_reports_unchanged() {
    let _lock = lock_env();
    let _home = HomeGuard::new("[gateway]\nenabled = false\nport = 7643\n");
    assert_eq!(
        set_gateway_enabled(false).expect("no-op disable"),
        ToggleOutcome::Unchanged { enabled: false }
    );
}
#[test]
fn revoke_removes_only_the_named_device() {
    let _lock = lock_env();
    let _home = HomeGuard::new("[gateway]\nenabled = true\n");
    registry(vec![
        device("phone-1", "my phone"),
        device("laptop-2", "laptop"),
    ])
    .save()
    .expect("seed registry");
    assert_eq!(revoke_device("my phone").expect("revoke"), vec!["my phone"]);
    let remaining = DeviceRegistry::load();
    assert_eq!(remaining.devices.len(), 1);
    assert_eq!(remaining.devices[0].id, "laptop-2");
    assert!(
        revoke_device("nobody").expect("revoke missing").is_empty(),
        "revoking an unknown device should report no matches"
    );
}
