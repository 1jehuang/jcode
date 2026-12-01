//! Purpose: Accept gateway connections and compose authentication, registry authority and relay services.
//! Invariants: Every connection shares the same durable registry authority and existing listener behavior remains compatible.
//! Outbound module/file tree:
//! crates/jcode-base/src/gateway.rs
//! ├── crates/jcode-base/src/gateway/auth.rs
//! ├── crates/jcode-base/src/gateway/authority.rs
//! ├── crates/jcode-base/src/gateway/config.rs
//! ├── crates/jcode-base/src/gateway/control.rs
//! ├── crates/jcode-base/src/gateway/http.rs
//! ├── crates/jcode-base/src/gateway/lifecycle_tests.rs
//! ├── crates/jcode-base/src/gateway/registry.rs
//! ├── crates/jcode-base/src/gateway/relay.rs
//! ├── crates/jcode-base/src/gateway_tests.rs
//! ├── external: anyhow [runtime]
//! └── external: tokio [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/gateway.rs
//! ├── crates/jcode-base/src/gateway/lifecycle_tests.rs
//! └── crates/jcode-base/src/lib.rs
use crate::logging;
use anyhow::Result;
use std::{net::SocketAddr, sync::Arc};
use tokio::net::TcpListener;
mod auth;
mod authority;
mod config;
pub mod control;
mod http;
mod registry;
mod relay;
use auth::{
    AuthorizedDevice, WsAuth, WsAuthSource, authorize_ws_device, extract_ws_auth, ws_error_response,
};
#[cfg(test)]
pub(crate) use auth::{is_valid_hex_token, parse_bearer_token, parse_query_token};
pub use config::*;
pub use control::{
    PairingInvite, RemoteCommand, RemoteStatus, ToggleOutcome, create_pairing_invite,
    parse_remote_command, revoke_device, set_gateway_enabled,
};
#[cfg(test)]
use http::find_header_end;
pub use jcode_gateway_types::{PairedDevice, PairingCode};
pub use registry::DeviceRegistry;

pub struct GatewayClient {
    pub stream: crate::transport::Stream,
    pub device_name: String,
    pub device_id: String,
}

pub async fn run_gateway(
    config: GatewayConfig,
    client_tx: tokio::sync::mpsc::UnboundedSender<GatewayClient>,
) -> Result<()> {
    let listener = TcpListener::bind(format!("{}:{}", config.bind_addr, config.port)).await?;
    let authority = authority::Authority::new(authority::path()?)?;
    run_listener(listener, authority, client_tx).await
}

async fn run_listener(
    listener: TcpListener,
    authority: authority::Authority,
    client_tx: tokio::sync::mpsc::UnboundedSender<GatewayClient>,
) -> Result<()> {
    logging::info(&format!(
        "WebSocket gateway listening on {}",
        listener.local_addr()?
    ));
    let monitor = authority.monitor();
    let accept = async {
        loop {
            let (stream, peer) = listener.accept().await?;
            let authority = authority.clone();
            let client_tx = client_tx.clone();
            tokio::spawn(async move {
                if let Err(error) = handle_connection(stream, peer, authority, client_tx).await {
                    logging::error(&format!("Gateway connection error from {peer}: {error}"));
                }
            });
        }
        #[allow(unreachable_code)]
        Ok::<_, anyhow::Error>(())
    };
    tokio::select! { result = accept => result, _ = monitor => Ok(()) }
}

async fn handle_connection(
    stream: tokio::net::TcpStream,
    peer: SocketAddr,
    authority: authority::Authority,
    client_tx: tokio::sync::mpsc::UnboundedSender<GatewayClient>,
) -> Result<()> {
    let mut peek = [0; 2048];
    let n = stream.peek(&mut peek).await?;
    let head = String::from_utf8_lossy(&peek[..n]);
    if head.lines().any(|line| {
        let lower = line.to_ascii_lowercase();
        lower.starts_with("upgrade:") && lower.contains("websocket")
    }) {
        relay::handle_ws_connection(stream, peer, authority, client_tx).await
    } else {
        http::handle_http(stream, peer, authority).await
    }
}

#[cfg(test)]
#[path = "gateway_tests.rs"]
mod gateway_tests;
#[cfg(test)]
#[path = "gateway/lifecycle_tests.rs"]
mod lifecycle_tests;
