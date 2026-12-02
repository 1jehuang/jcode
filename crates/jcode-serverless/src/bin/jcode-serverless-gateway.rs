// Purpose: Standalone jcode-serverless-gateway binary configured from environment variables.
//! Standalone deployable Serverless Gateway binary (`jcode-serverless-gateway`).
//!
//! Environment variables:
//! - `JCODE_GATEWAY_BIND`: listen address (default `0.0.0.0:8080`)
//! - `JCODE_GATEWAY_STORAGE_ROOT`: directory for per-tenant isolated stores (default `/var/lib/jcode-serverless`)
//! - `JCODE_AUTH_PROXY_URL`: URL of the out-of-process `jcode-auth-proxy` (default `http://127.0.0.1:8787`)
//! - `JCODE_PROXY_SIGNING_KEY`: shared secret used to verify `X-Jcode-Tenant-Grant`

use anyhow::{Context, Result};
use jcode_serverless::SecretString;
use jcode_serverless::auth_proxy::TenantGrantSigner;
use jcode_serverless::gateway::ServerlessGateway;
use std::net::SocketAddr;
use std::path::PathBuf;

#[tokio::main]
async fn main() -> Result<()> {
    let bind_addr: SocketAddr = std::env::var("JCODE_GATEWAY_BIND")
        .unwrap_or_else(|_| "0.0.0.0:8080".to_string())
        .parse()
        .context("invalid JCODE_GATEWAY_BIND")?;
    let storage_root = PathBuf::from(
        std::env::var("JCODE_GATEWAY_STORAGE_ROOT")
            .unwrap_or_else(|_| "/var/lib/jcode-serverless".to_string()),
    );
    let proxy_endpoint = std::env::var("JCODE_AUTH_PROXY_URL")
        .unwrap_or_else(|_| "http://127.0.0.1:8787".to_string());
    let signing_key = SecretString::new(
        std::env::var("JCODE_PROXY_SIGNING_KEY").context("JCODE_PROXY_SIGNING_KEY is required")?,
    );

    let gw = ServerlessGateway::start(
        bind_addr,
        storage_root,
        proxy_endpoint,
        TenantGrantSigner::new(signing_key),
    )
    .await?;
    eprintln!("jcode-serverless-gateway listening on {}", gw.addr());
    tokio::signal::ctrl_c().await?;
    Ok(())
}
