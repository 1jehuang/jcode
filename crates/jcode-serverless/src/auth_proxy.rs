//! Out-of-process Auth Proxy for multi-tenant serverless Jcode.
//!
//! The shared runtime never holds raw user API keys or OAuth tokens. Instead,
//! it attaches a short-lived signed `X-Jcode-Tenant-Grant` header and sends
//! outbound provider/MCP requests to this proxy. The proxy verifies the grant,
//! strips it, injects the tenant's real `Authorization: Bearer <secret>` header
//! from [`TenantSecretVault`], and forwards the request to the upstream host.

use crate::{SecretString, TenantId};
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

#[cfg(test)]
mod credential_tests;
mod oauth;
mod persistence;
#[cfg(test)]
mod persistence_tests;
#[cfg(test)]
mod reorder_tests;
mod request;
mod routing;
use routing::{VaultImport, VaultState};
pub(crate) use routing::{validate_routes, validate_upload};

pub const GRANT_HEADER: &str = "x-jcode-tenant-grant";
pub const PROVIDER_HEADER: &str = "x-jcode-provider";

fn now_unix_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Signs and verifies short-lived grants bound to `(tenant_id, provider, exp)`.
#[derive(Clone)]
pub struct TenantGrantSigner {
    signing_key: SecretString,
}

impl TenantGrantSigner {
    pub fn new(signing_key: SecretString) -> Self {
        Self { signing_key }
    }

    fn mac_hex(&self, payload: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.signing_key.expose().as_bytes());
        hasher.update(b":");
        hasher.update(payload.as_bytes());
        hex::encode(hasher.finalize())
    }

    pub fn issue(&self, tenant_id: &TenantId, provider: &str, ttl_s: u64) -> SecretString {
        let exp = now_unix_s().saturating_add(ttl_s);
        let payload = format!("{}:{}:{}", tenant_id.as_key(), provider, exp);
        let sig = self.mac_hex(&payload);
        SecretString::new(format!("{payload}.{sig}"))
    }

    /// Verify a grant token and return `(tenant_key, provider)`.
    pub fn verify(&self, token: &str) -> Result<(String, String)> {
        self.verify_with_expiry(token)
            .map(|(tenant, provider, _)| (tenant, provider))
    }

    pub(crate) fn verify_with_expiry(&self, token: &str) -> Result<(String, String, u64)> {
        let Some((payload, sig)) = token.rsplit_once('.') else {
            bail!("malformed tenant grant");
        };
        let expected = self.mac_hex(payload);
        if !ct_eq(sig.as_bytes(), expected.as_bytes()) {
            bail!("invalid tenant grant signature");
        }
        let mut parts = payload.splitn(3, ':');
        let tenant = parts.next().context("missing tenant")?;
        let provider = parts.next().context("missing provider")?;
        let exp: u64 = parts
            .next()
            .context("missing expiry")?
            .parse()
            .context("invalid expiry")?;
        if now_unix_s() > exp {
            bail!("tenant grant expired");
        }
        Ok((tenant.to_string(), provider.to_string(), exp))
    }
}

#[derive(Default)]
struct TenantLocks {
    // The caller can disconnect during a one-use refresh. The proxy must keep
    // imports out until its own durable commit, not just until the socket closes.
    snapshot: tokio::sync::RwLock<()>,
    slots: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl TenantLocks {
    fn slot(&self, slot: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(slot.to_owned())
            .or_default()
            .clone()
    }
}

/// Secret vault held exclusively inside the Auth Proxy process.
#[derive(Default, Clone)]
pub struct TenantSecretVault {
    state: Arc<RwLock<VaultState>>,
    locks: Arc<std::sync::Mutex<HashMap<String, Arc<TenantLocks>>>>,
    persistence: Option<Arc<persistence::VaultFile>>,
}

impl TenantSecretVault {
    pub fn new() -> Self {
        Self::default()
    }

    fn tenant_locks(&self, tenant: &str) -> Arc<TenantLocks> {
        self.locks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(tenant.to_owned())
            .or_default()
            .clone()
    }

    pub fn insert(&self, tenant_id: &TenantId, provider: &str, secret: SecretString) {
        let mut map = self.state.write().unwrap_or_else(|e| e.into_inner());
        let mut next = map.clone();
        next.secrets.insert(
            crate::isolation::credential_key(tenant_id.as_key(), provider),
            secret,
        );
        // Only an atomic snapshot can authorize alternate identities. A legacy
        // mutation must revoke policy rather than reuse stale slot metadata.
        next.oauth.remove(&crate::isolation::credential_key(
            tenant_id.as_key(),
            provider,
        ));
        next.routing.remove(tenant_id.as_key());
        let revision = next
            .revisions
            .entry(tenant_id.as_key().to_string())
            .or_default();
        *revision = revision.saturating_add(1);
        if self.persist_state(&next).is_ok() {
            *map = next;
        } else {
            eprintln!("auth proxy vault update could not be persisted");
        }
    }

    pub fn get(&self, tenant_key: &str, provider: &str) -> Option<SecretString> {
        if let Err(err) = self.flush_pending() {
            eprintln!("auth proxy vault flush failed: {err}");
            return None;
        }
        let map = self.state.read().unwrap_or_else(|e| e.into_inner());
        if !self.persistence_ready() {
            return None;
        }
        map.secrets
            .get(&crate::isolation::credential_key(tenant_key, provider))
            .cloned()
    }

    pub fn providers_for(&self, tenant_key: &str) -> Vec<String> {
        let map = self.state.read().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<String> = map
            .secrets
            .keys()
            .filter(|(t, _)| t == tenant_key)
            .map(|(_, p)| p.clone())
            .collect();
        out.sort();
        out
    }

    /// Non-secret summary of tenants and their stored provider names.
    pub fn summary(&self) -> Vec<(String, Vec<String>)> {
        let map = self.state.read().unwrap_or_else(|e| e.into_inner());
        let mut grouped: std::collections::BTreeMap<String, Vec<String>> =
            std::collections::BTreeMap::new();
        for (t, p) in map.secrets.keys() {
            grouped.entry(t.clone()).or_default().push(p.clone());
        }
        grouped
            .into_iter()
            .map(|(t, mut ps)| {
                ps.sort();
                (t, ps)
            })
            .collect()
    }
}

/// Minimal HTTP/1.1 Auth Proxy server that injects per-tenant `Authorization`
/// headers on the wire and forwards to `upstream_addr`.
pub struct AuthProxyServer {
    addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl AuthProxyServer {
    pub async fn start(
        bind_addr: SocketAddr,
        upstream_addr: SocketAddr,
        signer: TenantGrantSigner,
        vault: TenantSecretVault,
    ) -> Result<Self> {
        let listener = TcpListener::bind(bind_addr).await?;
        let addr = listener.local_addr()?;
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let signer = signer.clone();
                let vault = vault.clone();
                tokio::spawn(async move {
                    if let Err(error) =
                        handle_connection(stream, upstream_addr, signer, vault).await
                    {
                        eprintln!("auth proxy connection failed: {error:#}");
                    }
                });
            }
        });
        Ok(Self { addr, task })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }
}

impl Drop for AuthProxyServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn write_error(stream: &mut TcpStream, status: &str, body: &str) -> Result<()> {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.flush().await?;
    Ok(())
}

/// A base-provider grant also covers its numbered accounts (`provider#2`, ...).
/// A grant for a specific slot never authorizes its siblings or the primary.
fn credential_slot<'a>(provider: &'a str, requested: Option<&'a str>) -> Option<&'a str> {
    let Some(slot) = requested.filter(|&slot| slot != provider) else {
        return Some(provider);
    };
    let (base, suffix) = slot.split_once('#')?;
    (base == provider
        && !suffix.starts_with(['0', '+'])
        && suffix.parse::<usize>().is_ok_and(|n| n >= 2))
    .then_some(slot)
}

async fn handle_connection(
    mut client: TcpStream,
    upstream_addr: SocketAddr,
    signer: TenantGrantSigner,
    vault: TenantSecretVault,
) -> Result<()> {
    let mut reader = BufReader::new(&mut client);
    let mut head = (&mut reader).take(64 * 1024);
    let mut request_line = String::new();
    if head.read_line(&mut request_line).await? == 0 {
        return Ok(());
    }
    if !request_line
        .strip_suffix("\r\n")
        .is_some_and(|line| !line.is_empty() && !line.bytes().any(|b| b.is_ascii_control()))
    {
        return write_error(&mut client, "400 Bad Request", "invalid request line").await;
    }
    let mut headers = request::Headers::default();
    loop {
        let mut line = String::new();
        head.read_line(&mut line).await?;
        if line == "\r\n" {
            break;
        }
        if let Err((status, reason)) = headers.push(&line) {
            return write_error(&mut client, status, reason).await;
        }
    }

    if request_line.starts_with("GET /v1/vault/summary ") {
        let summary: Vec<serde_json::Value> = vault
            .summary()
            .into_iter()
            .map(|(tenant_id, providers)| {
                serde_json::json!({
                    "tenant_id": tenant_id,
                    "providers": providers,
                })
            })
            .collect();
        let resp_body = serde_json::json!({ "tenants": summary }).to_string();
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            resp_body.len(),
            resp_body
        );
        client.write_all(resp.as_bytes()).await?;
        client.flush().await?;
        return Ok(());
    }

    let Some(token) = headers.grant else {
        return write_error(&mut client, "403 Forbidden", "missing tenant grant").await;
    };
    let Ok((tenant_key, provider)) = signer.verify(&token) else {
        return write_error(&mut client, "403 Forbidden", "invalid tenant grant").await;
    };
    let requested_provider = headers.provider;
    let mut body = vec![0u8; headers.length.unwrap_or(0)];
    reader.read_exact(&mut body).await?;
    drop(reader);

    if request_line.starts_with("POST /v1/vault/import ") {
        let Ok(creds) = serde_json::from_slice::<VaultImport>(&body) else {
            return write_error(&mut client, "400 Bad Request", "invalid credentials json").await;
        };
        let Ok(tenant_id) = TenantId::remote(tenant_key) else {
            return write_error(&mut client, "403 Forbidden", "invalid tenant id").await;
        };
        let Ok((count, providers)) = vault.import_snapshot(&tenant_id, creds).await else {
            return write_error(&mut client, "400 Bad Request", "invalid routing snapshot").await;
        };
        let resp_body = serde_json::json!({
            "imported": count,
            "providers": providers,
        })
        .to_string();
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            resp_body.len(),
            resp_body
        );
        client.write_all(resp.as_bytes()).await?;
        client.flush().await?;
        return Ok(());
    }
    if request_line.starts_with("GET /v1/vault/routing ") {
        let body = vault.routing_snapshot(&tenant_key).to_string();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        client.write_all(response.as_bytes()).await?;
        client.flush().await?;
        return Ok(());
    }
    if request_line.starts_with("GET /v1/vault/providers ") {
        let providers = vault.providers_for(&tenant_key);
        let resp_body = serde_json::json!({ "providers": providers }).to_string();
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            resp_body.len(),
            resp_body
        );
        client.write_all(resp.as_bytes()).await?;
        client.flush().await?;
        return Ok(());
    }
    if request_line.starts_with("GET /v1/vault/credential ")
        || request_line.starts_with("POST /v1/vault/credential/refresh ")
    {
        let Some(slot) = credential_slot(&provider, requested_provider.as_deref()) else {
            return write_error(&mut client, "403 Forbidden", "provider mismatch").await;
        };
        let rejected: Option<serde_json::Value> = if request_line.starts_with("POST ") {
            match serde_json::from_slice(&body) {
                Ok(value) => Some(value),
                Err(_) => {
                    return write_error(
                        &mut client,
                        "400 Bad Request",
                        "invalid refresh request JSON",
                    )
                    .await;
                }
            }
        } else {
            None
        };
        let rejected_secret = rejected
            .as_ref()
            .and_then(|v| v["rejected_secret"].as_str());
        if request_line.starts_with("POST ") && rejected_secret.is_none() {
            return write_error(
                &mut client,
                "400 Bad Request",
                "missing rejected credential",
            )
            .await;
        }
        let snapshot = match vault
            .refreshed_credential(&tenant_key, slot, rejected_secret)
            .await
        {
            Ok(snapshot) => snapshot,
            Err(_) => {
                return write_error(
                    &mut client,
                    "503 Service Unavailable",
                    "credential refresh unavailable",
                )
                .await;
            }
        };
        let Some(snapshot) = snapshot else {
            return write_error(
                &mut client,
                "404 Not Found",
                "no secret for tenant/provider",
            )
            .await;
        };
        let resp_body = snapshot.to_string();
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            resp_body.len(),
            resp_body
        );
        client.write_all(resp.as_bytes()).await?;
        client.flush().await?;
        return Ok(());
    }
    let Some(slot) = credential_slot(&provider, requested_provider.as_deref()) else {
        return write_error(&mut client, "403 Forbidden", "provider mismatch").await;
    };
    let Ok(secret) = vault.refreshed_secret(&tenant_key, slot).await else {
        return write_error(
            &mut client,
            "503 Service Unavailable",
            "credential renewal unavailable",
        )
        .await;
    };
    let Some(secret) = secret else {
        return write_error(&mut client, "403 Forbidden", "no credential for tenant").await;
    };

    let mut upstream = TcpStream::connect(upstream_addr).await?;
    let mut out = String::new();
    out.push_str(&request_line);
    out.push_str(&headers.forward);
    out.push_str(&format!("Content-Length: {}\r\n", body.len()));
    out.push_str(&format!("Authorization: Bearer {}\r\n", secret.expose()));
    out.push_str("Connection: close\r\n\r\n");

    upstream.write_all(out.as_bytes()).await?;
    if !body.is_empty() {
        upstream.write_all(&body).await?;
    }
    upstream.flush().await?;

    let mut resp_buf = Vec::new();
    upstream.read_to_end(&mut resp_buf).await?;
    client.write_all(&resp_buf).await?;
    client.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Mock upstream LLM server that echoes back the `Authorization` header it received.
    async fn start_mock_upstream() -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let (addr, handle, _seen) = start_mock_upstream_with_body().await;
        (addr, handle)
    }

    /// Mock upstream that also records the exact request body bytes it read,
    /// so forwarding tests can assert the body arrived intact rather than
    /// trusting that a body-less request went through.
    async fn start_mock_upstream_with_body() -> (
        SocketAddr,
        tokio::task::JoinHandle<()>,
        std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen: std::sync::Arc<std::sync::Mutex<Vec<u8>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen_for_task = std::sync::Arc::clone(&seen);
        let handle = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let seen = std::sync::Arc::clone(&seen_for_task);
                tokio::spawn(async move {
                    let mut reader = BufReader::new(&mut sock);
                    let mut auth = String::new();
                    let mut content_length: Option<usize> = None;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).await.unwrap_or(0) == 0
                            || line == "\r\n"
                            || line == "\n"
                        {
                            break;
                        }
                        if let Some((k, v)) = line.split_once(':') {
                            if k.trim().eq_ignore_ascii_case("authorization") {
                                auth = v.trim().to_string();
                            } else if k.trim().eq_ignore_ascii_case("content-length") {
                                // The proxy normalizes duplicate equal lengths
                                // to one; any other shape is rejected before
                                // reaching the upstream.
                                content_length = Some(v.trim().parse().unwrap());
                            }
                        }
                    }
                    let mut body = vec![0u8; content_length.unwrap_or(0)];
                    if !body.is_empty() {
                        reader.read_exact(&mut body).await.unwrap();
                        seen.lock().unwrap().extend_from_slice(&body);
                    }
                    drop(reader);
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{auth}",
                        auth.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.flush().await;
                });
            }
        });
        (addr, handle, seen)
    }

    async fn send_proxy_request(
        proxy: SocketAddr,
        grant: Option<&str>,
        provider: Option<&str>,
    ) -> String {
        send_raw_proxy_request(proxy, grant, provider, "Content-Length: 0\r\n").await
    }

    /// Issue a raw request with caller-controlled extra headers, to exercise
    /// the framing rules the proxy must enforce before forwarding upstream.
    async fn send_raw_proxy_request(
        proxy: SocketAddr,
        grant: Option<&str>,
        provider: Option<&str>,
        extra_headers: &str,
    ) -> String {
        send_raw_proxy_request_with_body(proxy, grant, provider, extra_headers, &[]).await
    }

    /// Same as [`send_raw_proxy_request`], with a request body appended after
    /// the header block. The caller controls the declared `Content-Length`
    /// via `extra_headers`, so mismatched framing stays testable.
    async fn send_raw_proxy_request_with_body(
        proxy: SocketAddr,
        grant: Option<&str>,
        provider: Option<&str>,
        extra_headers: &str,
        body: &[u8],
    ) -> String {
        let mut sock = TcpStream::connect(proxy).await.unwrap();
        let mut req = String::from("POST /v1/messages HTTP/1.1\r\nHost: localhost\r\n");
        if let Some(g) = grant {
            req.push_str(&format!("{GRANT_HEADER}: {g}\r\n"));
        }
        if let Some(p) = provider {
            req.push_str(&format!("{PROVIDER_HEADER}: {p}\r\n"));
        }
        req.push_str(extra_headers);
        req.push_str("\r\n");
        sock.write_all(req.as_bytes()).await.unwrap();
        if !body.is_empty() {
            sock.write_all(body).await.unwrap();
        }
        sock.flush().await.unwrap();
        let mut resp = String::new();
        sock.read_to_string(&mut resp).await.unwrap();
        resp
    }

    #[tokio::test]
    async fn cross_tenant_canary_credentials_never_leak_across_proxy() {
        let (upstream_addr, _upstream) = start_mock_upstream().await;
        let signer = TenantGrantSigner::new(SecretString::new("proxy-master-signing-key"));
        let vault = TenantSecretVault::new();

        let tenant_a = TenantId::remote("tenant-a").unwrap();
        let tenant_b = TenantId::remote("tenant-b").unwrap();
        vault.insert(&tenant_a, "anthropic", SecretString::new("CANARY_SECRET_A"));
        vault.insert(&tenant_b, "anthropic", SecretString::new("CANARY_SECRET_B"));

        let proxy = AuthProxyServer::start(
            "127.0.0.1:0".parse().unwrap(),
            upstream_addr,
            signer.clone(),
            vault,
        )
        .await
        .unwrap();

        let grant_a = signer.issue(&tenant_a, "anthropic", 60);
        let grant_b = signer.issue(&tenant_b, "anthropic", 60);

        // Concurrent requests from Tenant A and Tenant B.
        let (resp_a, resp_b) = tokio::join!(
            send_proxy_request(proxy.addr(), Some(grant_a.expose()), Some("anthropic")),
            send_proxy_request(proxy.addr(), Some(grant_b.expose()), Some("anthropic")),
        );

        assert!(resp_a.contains("200 OK"), "{resp_a}");
        assert!(resp_a.contains("Bearer CANARY_SECRET_A"), "{resp_a}");
        assert!(!resp_a.contains("CANARY_SECRET_B"), "{resp_a}");

        assert!(resp_b.contains("200 OK"), "{resp_b}");
        assert!(resp_b.contains("Bearer CANARY_SECRET_B"), "{resp_b}");
        assert!(!resp_b.contains("CANARY_SECRET_A"), "{resp_b}");

        // Forged grant and provider mismatch are rejected with 403 and leak nothing.
        let forged = send_proxy_request(
            proxy.addr(),
            Some("tenant-a:anthropic:9999999999.deadbeef"),
            Some("anthropic"),
        )
        .await;
        assert!(forged.contains("403 Forbidden"), "{forged}");
        assert!(!forged.contains("CANARY_SECRET_A") && !forged.contains("CANARY_SECRET_B"));

        let wrong_provider =
            send_proxy_request(proxy.addr(), Some(grant_a.expose()), Some("openai")).await;
        assert!(wrong_provider.contains("403 Forbidden"), "{wrong_provider}");
    }

    /// Issue `GET /v1/vault/credential` against the proxy.
    async fn send_credential_request(
        proxy: SocketAddr,
        grant: Option<&str>,
        provider: Option<&str>,
    ) -> String {
        let mut sock = TcpStream::connect(proxy).await.unwrap();
        let mut req = String::from("GET /v1/vault/credential HTTP/1.1\r\nHost: localhost\r\n");
        if let Some(g) = grant {
            req.push_str(&format!("{GRANT_HEADER}: {g}\r\n"));
        }
        if let Some(p) = provider {
            req.push_str(&format!("{PROVIDER_HEADER}: {p}\r\n"));
        }
        req.push_str("Connection: close\r\n\r\n");
        sock.write_all(req.as_bytes()).await.unwrap();
        sock.flush().await.unwrap();
        let mut resp = String::new();
        sock.read_to_string(&mut resp).await.unwrap();
        resp
    }

    #[tokio::test]
    async fn credential_endpoint_rejects_provider_switching() {
        let (upstream_addr, _upstream) = start_mock_upstream().await;
        let signer = TenantGrantSigner::new(SecretString::new("proxy-master-signing-key"));
        let vault = TenantSecretVault::new();

        let tenant = TenantId::remote("tenant-a").unwrap();
        vault.insert(&tenant, "anthropic", SecretString::new("ANTHROPIC_SECRET"));
        vault.insert(&tenant, "openai", SecretString::new("OPENAI_SECRET"));

        let proxy = AuthProxyServer::start(
            "127.0.0.1:0".parse().unwrap(),
            upstream_addr,
            signer.clone(),
            vault,
        )
        .await
        .unwrap();

        let grant = signer.issue(&tenant, "anthropic", 60);

        // A grant for anthropic must not read the tenant's openai secret.
        let switched =
            send_credential_request(proxy.addr(), Some(grant.expose()), Some("openai")).await;
        assert!(switched.contains("403 Forbidden"), "{switched}");
        assert!(!switched.contains("OPENAI_SECRET"), "{switched}");

        // Matching or absent provider header still returns the granted secret.
        let ok =
            send_credential_request(proxy.addr(), Some(grant.expose()), Some("anthropic")).await;
        assert!(ok.contains("200 OK"), "{ok}");
        assert!(ok.contains("ANTHROPIC_SECRET"), "{ok}");

        let no_header = send_credential_request(proxy.addr(), Some(grant.expose()), None).await;
        assert!(no_header.contains("200 OK"), "{no_header}");
        assert!(no_header.contains("ANTHROPIC_SECRET"), "{no_header}");
    }

    #[tokio::test]
    async fn credential_endpoint_allows_numbered_backup_slots() {
        let (upstream_addr, _upstream) = start_mock_upstream().await;
        let signer = TenantGrantSigner::new(SecretString::new("proxy-master-signing-key"));
        let vault = TenantSecretVault::new();

        let tenant = TenantId::remote("tenant-a").unwrap();
        vault.insert(&tenant, "anthropic", SecretString::new("ANTHROPIC_PRIMARY"));
        vault.insert(
            &tenant,
            "anthropic#2",
            SecretString::new("ANTHROPIC_BACKUP"),
        );
        vault.insert(&tenant, "openai", SecretString::new("OPENAI_SECRET"));

        let proxy = AuthProxyServer::start(
            "127.0.0.1:0".parse().unwrap(),
            upstream_addr,
            signer.clone(),
            vault,
        )
        .await
        .unwrap();

        let grant = signer.issue(&tenant, "anthropic", 60);

        // A grant for anthropic may read its numbered backup slot.
        let backup =
            send_credential_request(proxy.addr(), Some(grant.expose()), Some("anthropic#2")).await;
        assert!(backup.contains("200 OK"), "{backup}");
        assert!(backup.contains("ANTHROPIC_BACKUP"), "{backup}");
        assert!(!backup.contains("ANTHROPIC_PRIMARY"), "{backup}");

        // Slots of another provider stay rejected.
        let cross =
            send_credential_request(proxy.addr(), Some(grant.expose()), Some("openai#2")).await;
        assert!(cross.contains("403 Forbidden"), "{cross}");

        // Absent header still yields the granted primary secret.
        let primary = send_credential_request(proxy.addr(), Some(grant.expose()), None).await;
        assert!(primary.contains("ANTHROPIC_PRIMARY"), "{primary}");
    }

    #[tokio::test]
    async fn forward_path_keeps_the_slot_rule_for_pinned_grants() {
        let (upstream_addr, _upstream) = start_mock_upstream().await;
        let signer = TenantGrantSigner::new(SecretString::new("proxy-master-signing-key"));
        let vault = TenantSecretVault::new();

        let tenant = TenantId::remote("tenant-a").unwrap();
        vault.insert(&tenant, "anthropic", SecretString::new("ANTHROPIC_PRIMARY"));
        vault.insert(
            &tenant,
            "anthropic#2",
            SecretString::new("ANTHROPIC_BACKUP"),
        );
        vault.insert(
            &tenant,
            "anthropic#3",
            SecretString::new("ANTHROPIC_SIBLING"),
        );
        vault.insert(&tenant, "openai", SecretString::new("OPENAI_SECRET"));

        let proxy = AuthProxyServer::start(
            "127.0.0.1:0".parse().unwrap(),
            upstream_addr,
            signer.clone(),
            vault,
        )
        .await
        .unwrap();

        // A primary grant forwards its numbered backup, never another provider.
        let primary = signer.issue(&tenant, "anthropic", 60);
        let backup =
            send_proxy_request(proxy.addr(), Some(primary.expose()), Some("anthropic#2")).await;
        assert!(backup.contains("200 OK"), "{backup}");
        assert!(backup.contains("Bearer ANTHROPIC_BACKUP"), "{backup}");
        assert!(!backup.contains("ANTHROPIC_PRIMARY"), "{backup}");
        let cross = send_proxy_request(proxy.addr(), Some(primary.expose()), Some("openai")).await;
        assert!(cross.contains("403 Forbidden"), "{cross}");

        // A grant pinned to one slot reaches neither the primary nor a sibling.
        let pinned = signer.issue(&tenant, "anthropic#2", 60);
        for other in ["anthropic", "anthropic#3", "openai"] {
            let resp = send_proxy_request(proxy.addr(), Some(pinned.expose()), Some(other)).await;
            assert!(resp.contains("403 Forbidden"), "{other}: {resp}");
            assert!(!resp.contains("Bearer "), "{other}: {resp}");
        }
        let own =
            send_proxy_request(proxy.addr(), Some(pinned.expose()), Some("anthropic#2")).await;
        assert!(own.contains("200 OK"), "{own}");
        assert!(own.contains("Bearer ANTHROPIC_BACKUP"), "{own}");
    }

    #[tokio::test]
    async fn conflicting_te_and_cl_is_rejected_with_400() {
        let (upstream_addr, _upstream) = start_mock_upstream().await;
        let signer = TenantGrantSigner::new(SecretString::new("proxy-master-signing-key"));
        let vault = TenantSecretVault::new();
        let tenant = TenantId::remote("tenant-a").unwrap();
        vault.insert(&tenant, "anthropic", SecretString::new("CANARY_SECRET_A"));
        let proxy = AuthProxyServer::start(
            "127.0.0.1:0".parse().unwrap(),
            upstream_addr,
            signer.clone(),
            vault,
        )
        .await
        .unwrap();
        let grant = signer.issue(&tenant, "anthropic", 60);

        let resp = send_raw_proxy_request(
            proxy.addr(),
            Some(grant.expose()),
            None,
            "Content-Length: 5\r\nTransfer-Encoding: chunked\r\n",
        )
        .await;
        assert!(resp.contains("400 Bad Request"), "{resp}");
        assert!(resp.contains("unsupported transfer encoding"), "{resp}");
    }

    #[tokio::test]
    async fn invalid_content_length_is_rejected_with_400() {
        let (upstream_addr, _upstream) = start_mock_upstream().await;
        let signer = TenantGrantSigner::new(SecretString::new("proxy-master-signing-key"));
        let vault = TenantSecretVault::new();
        let tenant = TenantId::remote("tenant-a").unwrap();
        vault.insert(&tenant, "anthropic", SecretString::new("CANARY_SECRET_A"));
        let proxy = AuthProxyServer::start(
            "127.0.0.1:0".parse().unwrap(),
            upstream_addr,
            signer.clone(),
            vault,
        )
        .await
        .unwrap();
        let grant = signer.issue(&tenant, "anthropic", 60);

        let resp = send_raw_proxy_request(
            proxy.addr(),
            Some(grant.expose()),
            None,
            "Content-Length: 12abc\r\n",
        )
        .await;
        assert!(resp.contains("400 Bad Request"), "{resp}");
        assert!(resp.contains("invalid content length"), "{resp}");
    }

    #[tokio::test]
    async fn conflicting_duplicate_content_length_is_rejected_with_400() {
        let (upstream_addr, _upstream) = start_mock_upstream().await;
        let signer = TenantGrantSigner::new(SecretString::new("proxy-master-signing-key"));
        let vault = TenantSecretVault::new();
        let tenant = TenantId::remote("tenant-a").unwrap();
        vault.insert(&tenant, "anthropic", SecretString::new("CANARY_SECRET_A"));
        let proxy = AuthProxyServer::start(
            "127.0.0.1:0".parse().unwrap(),
            upstream_addr,
            signer.clone(),
            vault,
        )
        .await
        .unwrap();
        let grant = signer.issue(&tenant, "anthropic", 60);

        // Either ordering of the two values must hit the reject branch; the
        // proxy must never silently pick one of the lengths.
        for extra in [
            "Content-Length: 5\r\nContent-Length: 6\r\n",
            "Content-Length: 6\r\nContent-Length: 5\r\n",
        ] {
            let resp =
                send_raw_proxy_request(proxy.addr(), Some(grant.expose()), None, extra).await;
            assert!(resp.contains("400 Bad Request"), "{resp}");
            assert!(resp.contains("conflicting content lengths"), "{resp}");
        }
    }

    #[tokio::test]
    async fn equal_duplicate_content_length_is_forwarded_with_body_intact() {
        let (upstream_addr, _upstream, seen_body) = start_mock_upstream_with_body().await;
        let signer = TenantGrantSigner::new(SecretString::new("proxy-master-signing-key"));
        let vault = TenantSecretVault::new();
        let tenant = TenantId::remote("tenant-a").unwrap();
        vault.insert(&tenant, "anthropic", SecretString::new("CANARY_SECRET_A"));
        let proxy = AuthProxyServer::start(
            "127.0.0.1:0".parse().unwrap(),
            upstream_addr,
            signer.clone(),
            vault,
        )
        .await
        .unwrap();
        let grant = signer.issue(&tenant, "anthropic", 60);

        // Same value twice is a legal if redundant framing; the request goes
        // through with the body read per the single agreed length. A nonempty
        // body must arrive upstream byte-for-byte, or a forwarding path that
        // dropped or truncated the body would still pass this test.
        let body = b"{\"model\":\"claude\",\"prompt\":\"hello\"}";
        let resp = send_raw_proxy_request_with_body(
            proxy.addr(),
            Some(grant.expose()),
            None,
            "Content-Length: 35\r\nContent-Length: 35\r\n",
            body,
        )
        .await;
        assert!(resp.contains("200 OK"), "{resp}");
        assert!(resp.contains("Bearer CANARY_SECRET_A"), "{resp}");
        assert_eq!(
            seen_body.lock().unwrap().as_slice(),
            body,
            "upstream must receive the request body exactly as sent"
        );
    }
}
