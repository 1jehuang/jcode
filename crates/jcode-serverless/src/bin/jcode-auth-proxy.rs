// Purpose: Standalone jcode-auth-proxy binary configured from environment variables.
//! Standalone deployable Auth Proxy binary (`jcode-auth-proxy`).
//!
//! Environment variables:
//! - `JCODE_PROXY_BIND`: listen address (default `127.0.0.1:8787`)
//! - `JCODE_PROXY_UPSTREAM`: upstream provider socket address (e.g. `127.0.0.1:8788`)
//! - `JCODE_PROXY_SIGNING_KEY`: shared secret used to verify `X-Jcode-Tenant-Grant`
//! - `JCODE_PROXY_VAULT_FILE`: optional JSON file mapping `tenant_id -> { provider -> secret }`

use anyhow::{Context, Result};
use jcode_serverless::auth_proxy::{AuthProxyServer, TenantGrantSigner, TenantSecretVault};
use jcode_serverless::{SecretString, TenantId};
use std::collections::HashMap;
use std::net::SocketAddr;

#[tokio::main]
async fn main() -> Result<()> {
    let bind_addr: SocketAddr = std::env::var("JCODE_PROXY_BIND")
        .unwrap_or_else(|_| "127.0.0.1:8787".to_string())
        .parse()
        .context("invalid JCODE_PROXY_BIND")?;
    let upstream_addr: SocketAddr = std::env::var("JCODE_PROXY_UPSTREAM")
        .context("JCODE_PROXY_UPSTREAM is required")?
        .parse()
        .context("invalid JCODE_PROXY_UPSTREAM")?;
    let signing_key = SecretString::new(
        std::env::var("JCODE_PROXY_SIGNING_KEY").context("JCODE_PROXY_SIGNING_KEY is required")?,
    );

    let vault = TenantSecretVault::new();
    if let Ok(path) = std::env::var("JCODE_PROXY_VAULT_FILE") {
        let raw = std::fs::read_to_string(&path)
            .with_context(|| format!("failed to read JCODE_PROXY_VAULT_FILE `{path}`"))?;
        let parsed: HashMap<String, HashMap<String, String>> =
            serde_json::from_str(&raw).context("invalid JSON in JCODE_PROXY_VAULT_FILE")?;
        for (tenant, providers) in parsed {
            let tenant_id = TenantId::remote(tenant)?;
            for (provider, secret) in providers {
                vault.insert(&tenant_id, &provider, SecretString::new(secret));
            }
        }
    }

    let server = AuthProxyServer::start(
        bind_addr,
        upstream_addr,
        TenantGrantSigner::new(signing_key),
        vault,
    )
    .await?;
    eprintln!("jcode-auth-proxy listening on {}", server.addr());
    tokio::signal::ctrl_c().await?;
    Ok(())
}
