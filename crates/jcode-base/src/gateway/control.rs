//! Purpose: Apply gateway remote configuration, status and token revocation actions.
//! Invariants: Revocation and configuration actions preserve existing control responses and durable authority ordering.
//! Outbound module/file tree:
//! crates/jcode-base/src/gateway/control.rs
//! ├── crates/jcode-base/src/config.rs
//! ├── crates/jcode-base/src/gateway/authority.rs
//! ├── crates/jcode-base/src/gateway/config.rs
//! ├── crates/jcode-base/src/gateway/control_tests.rs
//! ├── crates/jcode-base/src/gateway/registry.rs
//! └── crates/jcode-base/src/logging.rs
//! Inbound consuming file tree:
//! crates/jcode-base/src/gateway/control.rs
//! ├── crates/jcode-base/src/gateway.rs
//! ├── crates/jcode-base/src/gateway/control_tests.rs
//! └── crates/jcode-base/src/gateway/lifecycle_tests.rs
use super::{DeviceRegistry, resolve_connect_host};
use anyhow::Result;
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteCommand {
    Cloud,
    Status,
    On,
    Off,
    Pair,
    Revoke(String),
    Help,
}
pub fn parse_remote_command(input: &str) -> Option<Result<RemoteCommand, String>> {
    let rest = input
        .trim()
        .strip_prefix("/remote")
        .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))?;
    let mut parts = rest.split_whitespace();
    let Some(sub) = parts.next() else {
        return Some(Ok(RemoteCommand::Cloud));
    };
    let command = match sub.to_ascii_lowercase().as_str() {
        "cloud" | "setup" => RemoteCommand::Cloud,
        "status" | "local" => RemoteCommand::Status,
        "on" | "enable" => RemoteCommand::On,
        "off" | "disable" => RemoteCommand::Off,
        "pair" => RemoteCommand::Pair,
        "help" => RemoteCommand::Help,
        "revoke" | "unpair" => {
            let target = parts.clone().collect::<Vec<_>>().join(" ");
            if target.trim().is_empty() {
                return Some(Err("Usage: /remote revoke <device-id-or-name>".to_string()));
            }
            RemoteCommand::Revoke(target.trim().to_string())
        }
        other => {
            return Some(Err(format!(
                "Unknown /remote subcommand: {other}\nUsage: /remote [cloud|status|on|off|pair|revoke <device>]"
            )));
        }
    };
    if !matches!(command, RemoteCommand::Revoke(_)) && parts.next().is_some() {
        return Some(Err(format!(
            "/remote {sub} takes no arguments\nUsage: /remote [cloud|status|on|off|pair|revoke <device>]"
        )));
    }
    Some(Ok(command))
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceSummary {
    pub id: String,
    pub name: String,
    pub paired_at: String,
    pub last_seen: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteStatus {
    pub enabled: bool,
    pub port: u16,
    pub bind_addr: String,
    pub connect_host: String,
    pub host_unknown: bool,
    pub devices: Vec<DeviceSummary>,
}
impl RemoteStatus {
    pub fn load() -> Self {
        let config = crate::config::config().gateway.clone();
        Self::from_parts(
            config.enabled,
            config.port,
            &config.bind_addr,
            DeviceRegistry::load(),
        )
    }
    fn from_parts(enabled: bool, port: u16, bind_addr: &str, registry: DeviceRegistry) -> Self {
        let connect_host = resolve_connect_host(bind_addr);
        Self {
            enabled,
            port,
            bind_addr: bind_addr.to_string(),
            host_unknown: connect_host == super::UNKNOWN_CONNECT_HOST,
            connect_host,
            devices: registry
                .devices
                .into_iter()
                .map(|d| DeviceSummary {
                    id: d.id,
                    name: d.name,
                    paired_at: d.paired_at,
                    last_seen: d.last_seen,
                })
                .collect(),
        }
    }
    pub fn dial_address(&self) -> String {
        format!("{}:{}", self.connect_host, self.port)
    }
    pub fn to_markdown(&self) -> String {
        let mut out = String::from("**Remote access**\n\n");
        if self.enabled {
            out.push_str(&format!(
                "- Gateway: **on**, listening on `{}:{}`\n",
                self.bind_addr, self.port
            ));
            out.push_str(&format!(
                "- Dial from another machine: `{}`\n",
                self.dial_address()
            ));
        } else {
            out.push_str("- Gateway: **off**\n");
        }
        if self.devices.is_empty() {
            out.push_str("- Paired devices: none\n");
        } else {
            out.push_str(&format!("- Paired devices: {}\n", self.devices.len()));
            for device in &self.devices {
                out.push_str(&format!(
                    "  - `{}` ({}), last seen {}\n",
                    device.name, device.id, device.last_seen
                ));
            }
        }
        out.push('\n');
        if !self.enabled {
            out.push_str("Run `/remote on` to enable, then `/remote pair` to add a device.\n");
        } else if self.devices.is_empty() {
            out.push_str("Run `/remote pair` to authorize a device.\n");
        }
        if self.enabled && self.host_unknown {
            out.push_str("\nCould not determine a reachable address for this machine. Set `JCODE_GATEWAY_HOST` to a hostname or IP the other machine can reach.\n");
        }
        if self.enabled && is_wildcard_bind(&self.bind_addr) {
            out.push_str("\nThe gateway accepts connections from any address that can reach this port. Keep it on a trusted network such as Tailscale rather than the public internet.\n");
        }
        out
    }
}
pub fn is_wildcard_bind(bind_addr: &str) -> bool {
    bind_addr == "0.0.0.0" || bind_addr == "::"
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToggleOutcome {
    Changed { enabled: bool },
    Unchanged { enabled: bool },
}
/// Listener configuration changes take effect on server restart.
pub fn set_gateway_enabled(enabled: bool) -> Result<ToggleOutcome> {
    let mut config = crate::config::Config::load();
    if config.gateway.enabled == enabled {
        return Ok(ToggleOutcome::Unchanged { enabled });
    }
    config.gateway.enabled = enabled;
    config.save()?;
    crate::logging::info(&format!(
        "gateway: {} via /remote",
        if enabled { "enabled" } else { "disabled" }
    ));
    Ok(ToggleOutcome::Changed { enabled })
}
pub fn revoke_device(target: &str) -> Result<Vec<String>> {
    let removed = super::authority::revoke(super::authority::path()?, target)?;
    if !removed.is_empty() {
        crate::logging::info(&format!(
            "gateway: revoked device(s) {}",
            removed.join(", ")
        ));
    }
    Ok(removed)
}
#[derive(Debug, Clone)]
pub struct PairingInvite {
    pub code: String,
    pub dial_address: String,
    pub uri: String,
    pub gateway_enabled: bool,
}
impl PairingInvite {
    pub fn spaced_code(&self) -> String {
        if self.code.len() == 6 {
            format!("{} {}", &self.code[..3], &self.code[3..])
        } else {
            self.code.clone()
        }
    }
}
pub fn create_pairing_invite() -> Result<PairingInvite> {
    let status = RemoteStatus::load();
    let authority = super::authority::Authority::new(super::authority::path()?)?;
    let code = authority.update(|registry| Ok(registry.generate_pairing_code()))?;
    Ok(PairingInvite {
        uri: format!(
            "jcode://pair?host={}&port={}&code={}",
            status.connect_host, status.port, code
        ),
        dial_address: status.dial_address(),
        gateway_enabled: status.enabled,
        code,
    })
}
#[cfg(test)]
#[path = "control_tests.rs"]
mod tests;
