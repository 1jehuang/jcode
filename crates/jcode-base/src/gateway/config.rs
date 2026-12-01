//! Purpose: Resolve gateway host settings and platform defaults.
//! Invariants: Existing host resolution precedence and defaults remain compatible.
//! Outbound module/file tree:
//! crates/jcode-base/src/gateway/config.rs
//! ├── crates/jcode-base/src/logging.rs
//! ├── external: dirs [runtime]
//! ├── external: serde_json [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/gateway/config.rs
//! ├── crates/jcode-base/src/gateway.rs
//! ├── crates/jcode-base/src/gateway/control.rs
//! └── crates/jcode-base/src/gateway/http.rs
use crate::logging;
pub const DEFAULT_PORT: u16 = 7643;
pub const UNKNOWN_CONNECT_HOST: &str = "<this-machine>";
#[derive(Debug, Clone)]
pub struct GatewayConfig {
    pub port: u16,
    pub bind_addr: String,
    pub enabled: bool,
}
impl Default for GatewayConfig {
    fn default() -> Self {
        Self {
            port: DEFAULT_PORT,
            bind_addr: "0.0.0.0".into(),
            enabled: false,
        }
    }
}
pub fn parse_tailscale_dns_name(status_json: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(status_json).ok()?;
    let name = value
        .get("Self")?
        .get("DNSName")?
        .as_str()?
        .trim()
        .trim_end_matches('.')
        .to_string();
    if name.is_empty() { None } else { Some(name) }
}
pub fn detect_tailscale_dns_name() -> Option<String> {
    let output = std::process::Command::new("tailscale")
        .args(["status", "--json"])
        .output()
        .ok()?;
    if output.status.success() {
        parse_tailscale_dns_name(&output.stdout)
    } else {
        None
    }
}
pub fn resolve_connect_host(bind_addr: &str) -> String {
    if bind_addr != "0.0.0.0" && bind_addr != "::" {
        return bind_addr.to_string();
    }
    std::env::var("JCODE_GATEWAY_HOST")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(detect_tailscale_dns_name)
        .or_else(system_hostname)
        .unwrap_or_else(|| UNKNOWN_CONNECT_HOST.to_string())
}
fn system_hostname() -> Option<String> {
    if let Some(host) = std::env::var("HOSTNAME")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return Some(host);
    }
    match std::process::Command::new("hostname").output() {
        Ok(output) if output.status.success() => {
            let host = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if host.is_empty() { None } else { Some(host) }
        }
        result => {
            logging::info(&format!("gateway: cannot infer hostname: {result:?}"));
            None
        }
    }
}
pub(super) fn default_client_working_dir() -> String {
    std::env::current_dir()
        .ok()
        .filter(|p| p.is_absolute())
        .or_else(dirs::home_dir)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| "/".to_string())
}
