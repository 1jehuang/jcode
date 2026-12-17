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
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

mod oauth;
mod persistence;
#[cfg(test)]
mod persistence_tests;
#[cfg(test)]
mod reorder_tests;
mod routing;
use routing::{VaultImport, VaultState};
pub(crate) use routing::{validate_routes, validate_upload};

pub const GRANT_HEADER: &str = "x-jcode-tenant-grant";
pub const PROVIDER_HEADER: &str = "x-jcode-provider";

// This proxy handles one HTTP/1.x request per connection and does not
// implement chunked transfer decoding.
const MAX_REQUEST_LINE_BYTES: usize = 8 * 1024;
const MAX_HEADER_LINE_BYTES: usize = 8 * 1024;
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_HEADER_COUNT: usize = 100;
const MAX_REQUEST_BODY_BYTES: usize = 64 * 1024 * 1024;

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

fn is_http_token(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, 33 | 35..=39 | 42..=43 | 45..=46 | 94..=96 | 124 | 126)
        })
}

fn is_valid_http_field_value(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte == b'\t' || (0x20..=0x7e).contains(&byte))
}

fn is_hop_by_hop_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "connection"
            | "keep-alive"
            | "proxy-connection"
            | "proxy-authorization"
            | "proxy-authenticate"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

fn provider_slot_matches_grant(slot: &str, granted_provider: &str) -> bool {
    // BYOK account pools use slots such as "openai#2". The signed grant binds
    // the provider family; a caller may choose a slot only within that family.
    slot.split('#').next() == Some(granted_provider)
}

async fn read_bounded_http_line<R>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<Option<Vec<u8>>>
where
    R: AsyncBufRead + Unpin,
{
    let mut line = Vec::new();
    loop {
        let (chunk, has_newline) = {
            let available = reader.fill_buf().await?;
            if available.is_empty() {
                if line.is_empty() {
                    return Ok(None);
                }
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "truncated HTTP line",
                ));
            }
            let newline = available.iter().position(|byte| *byte == b'\n');
            let take = newline.map_or(available.len(), |index| index + 1);
            (available[..take].to_vec(), newline.is_some())
        };
        if line.len().saturating_add(chunk.len()) > max_bytes {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "HTTP line exceeds configured limit",
            ));
        }
        reader.consume(chunk.len());
        line.extend_from_slice(&chunk);
        if has_newline {
            break;
        }
    }

    if !line.ends_with(b"\r\n") {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "HTTP lines must end in CRLF",
        ));
    }
    line.truncate(line.len() - 2);
    Ok(Some(line))
}

async fn handle_connection(
    mut client: TcpStream,
    upstream_addr: SocketAddr,
    signer: TenantGrantSigner,
    vault: TenantSecretVault,
) -> Result<()> {
    let mut reader = BufReader::new(&mut client);
    let request_line = match read_bounded_http_line(&mut reader, MAX_REQUEST_LINE_BYTES).await {
        Ok(Some(line)) if !line.is_empty() && line.is_ascii() => {
            String::from_utf8(line).expect("ASCII request line is valid UTF-8")
        }
        Ok(None) => return Ok(()),
        _ => {
            return write_error(&mut client, "400 Bad Request", "invalid HTTP request line")
                .await;
        }
    };
    let request_parts: Vec<_> = request_line.split_whitespace().collect();
    if request_parts.len() != 3
        || !matches!(request_parts[2], "HTTP/1.0" | "HTTP/1.1")
        || !is_http_token(request_parts[0])
    {
        return write_error(&mut client, "400 Bad Request", "invalid HTTP request line").await;
    }

    let mut headers = Vec::new();
    let mut grant_token: Option<String> = None;
    let mut requested_provider: Option<String> = None;
    let mut content_length: Option<usize> = None;
    let mut connection_headers = HashSet::new();
    let mut header_bytes = 0usize;
    let mut header_count = 0usize;
    let mut ended_headers = false;

    loop {
        let line = match read_bounded_http_line(&mut reader, MAX_HEADER_LINE_BYTES).await {
            Ok(Some(line)) => line,
            Ok(None) | Err(_) => {
                return write_error(&mut client, "400 Bad Request", "malformed HTTP headers").await;
            }
        };
        if line.is_empty() {
            ended_headers = true;
            break;
        }

        header_count += 1;
        header_bytes = header_bytes.saturating_add(line.len().saturating_add(2));
        if header_count > MAX_HEADER_COUNT || header_bytes > MAX_HEADER_BYTES {
            return write_error(
                &mut client,
                "431 Request Header Fields Too Large",
                "request headers exceed the proxy limit",
            )
            .await;
        }
        if !line.is_ascii() {
            return write_error(&mut client, "400 Bad Request", "invalid HTTP header").await;
        }
        let line = String::from_utf8(line).expect("ASCII header is valid UTF-8");
        let Some((key, raw_value)) = line.split_once(':') else {
            return write_error(&mut client, "400 Bad Request", "invalid HTTP header").await;
        };
        if key != key.trim() || !is_http_token(key) {
            return write_error(&mut client, "400 Bad Request", "invalid HTTP header name").await;
        }
        let value = raw_value
            .trim_matches(|ch| ch == ' ' || ch == '\t')
            .to_string();
        if !is_valid_http_field_value(&value) {
            return write_error(&mut client, "400 Bad Request", "invalid HTTP header value").await;
        }

        let key_lower = key.to_ascii_lowercase();
        if key_lower == GRANT_HEADER {
            if grant_token.replace(value).is_some() {
                return write_error(&mut client, "400 Bad Request", "duplicate tenant grant").await;
            }
            continue;
        }
        if key_lower == PROVIDER_HEADER {
            if requested_provider.replace(value).is_some() {
                return write_error(&mut client, "400 Bad Request", "duplicate provider header").await;
            }
            continue;
        }
        if key_lower == "authorization" || key_lower == "proxy-authorization" {
            // Never trust caller-supplied credentials; inject only from the vault.
            continue;
        }
        if key_lower == "content-length" {
            if content_length.is_some()
                || value.is_empty()
                || !value.bytes().all(|byte| byte.is_ascii_digit())
            {
                return write_error(&mut client, "400 Bad Request", "invalid content length").await;
            }
            let parsed = match value.parse::<usize>() {
                Ok(length) => length,
                Err(_) => {
                    return write_error(&mut client, "400 Bad Request", "invalid content length")
                        .await;
                }
            };
            content_length = Some(parsed);
            headers.push((key.to_string(), value));
            continue;
        }
        if key_lower == "transfer-encoding" {
            return write_error(
                &mut client,
                "400 Bad Request",
                "transfer encoding is not supported by the auth proxy",
            )
            .await;
        }
        if key_lower == "connection" {
            for nominated in value.split(',') {
                let nominated = nominated.trim();
                if !is_http_token(nominated) {
                    return write_error(
                        &mut client,
                        "400 Bad Request",
                        "invalid connection header",
                    )
                    .await;
                }
                let nominated = nominated.to_ascii_lowercase();
                // The proxy owns request framing. A Connection option cannot
                // turn the framing fields into hop-by-hop metadata.
                if matches!(nominated.as_str(), "content-length" | "transfer-encoding") {
                    return write_error(
                        &mut client,
                        "400 Bad Request",
                        "connection header cannot nominate request framing",
                    )
                    .await;
                }
                connection_headers.insert(nominated);
            }
            continue;
        }
        if key_lower == "expect" {
            return write_error(
                &mut client,
                "417 Expectation Failed",
                "expectation handling is not supported by the auth proxy",
            )
            .await;
        }
        if key_lower == "upgrade" {
            return write_error(
                &mut client,
                "501 Not Implemented",
                "protocol upgrades are not supported by the auth proxy",
            )
            .await;
        }

        headers.push((key.to_string(), value));
    }

    if !ended_headers {
        return write_error(
            &mut client,
            "431 Request Header Fields Too Large",
            "too many request headers",
        )
        .await;
    }

    // Authenticate before reading or allocating the request body. The summary
    // endpoint is intentionally local/unauthenticated; every other route must
    // present a valid signed tenant grant before the proxy consumes body bytes.
    let verified_grant = if request_line.starts_with("GET /v1/vault/summary ") {
        None
    } else {
        let Some(token) = grant_token.as_deref() else {
            return write_error(&mut client, "403 Forbidden", "missing tenant grant").await;
        };
        let Ok(grant) = signer.verify(token) else {
            return write_error(&mut client, "403 Forbidden", "invalid tenant grant").await;
        };
        Some(grant)
    };

    let content_length = content_length.unwrap_or(0);
    if content_length > MAX_REQUEST_BODY_BYTES {
        return write_error(
            &mut client,
            "413 Payload Too Large",
            "request body exceeds the auth proxy limit",
        )
        .await;
    }
    let mut body = vec![0u8; content_length];
    if !body.is_empty() && reader.read_exact(&mut body).await.is_err() {
        return write_error(&mut client, "400 Bad Request", "truncated request body").await;
    }
    drop(reader);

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

    let Some((tenant_key, provider)) = verified_grant else {
        return write_error(&mut client, "403 Forbidden", "missing tenant grant").await;
    };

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
        let lookup_provider = requested_provider.as_deref().unwrap_or(&provider);
        if !provider_slot_matches_grant(lookup_provider, &provider) {
            return write_error(&mut client, "403 Forbidden", "provider mismatch").await;
        }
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
            .refreshed_credential(&tenant_key, lookup_provider, rejected_secret)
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
    if let Some(req_prov) = requested_provider
        && req_prov != provider
    {
        return write_error(&mut client, "403 Forbidden", "provider mismatch").await;
    }
    let Ok(secret) = vault.refreshed_secret(&tenant_key, &provider).await else {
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
    out.push_str("\r\n");
    for (k, v) in headers {
        let normalized = k.to_ascii_lowercase();
        if !connection_headers.contains(&normalized) && !is_hop_by_hop_header(&normalized) {
            out.push_str(&format!("{k}: {v}\r\n"));
        }
    }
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
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut reader = BufReader::new(&mut sock);
                    let mut auth = String::new();
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).await.unwrap_or(0) == 0
                            || line == "\r\n"
                            || line == "\n"
                        {
                            break;
                        }
                        if let Some((k, v)) = line.split_once(':')
                            && k.trim().eq_ignore_ascii_case("authorization")
                        {
                            auth = v.trim().to_string();
                        }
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
        (addr, handle)
    }

    async fn send_proxy_request(
        proxy: SocketAddr,
        grant: Option<&str>,
        provider: Option<&str>,
    ) -> String {
        let mut sock = TcpStream::connect(proxy).await.unwrap();
        let mut req = String::from("POST /v1/messages HTTP/1.1\r\nHost: localhost\r\n");
        if let Some(g) = grant {
            req.push_str(&format!("{GRANT_HEADER}: {g}\r\n"));
        }
        if let Some(p) = provider {
            req.push_str(&format!("{PROVIDER_HEADER}: {p}\r\n"));
        }
        req.push_str("Content-Length: 0\r\nConnection: close\r\n\r\n");
        sock.write_all(req.as_bytes()).await.unwrap();
        sock.flush().await.unwrap();
        let mut resp = String::new();
        sock.read_to_string(&mut resp).await.unwrap();
        resp
    }

    async fn send_raw_proxy_request(proxy: SocketAddr, request: &str) -> String {
        let mut sock = TcpStream::connect(proxy).await.unwrap();
        sock.write_all(request.as_bytes()).await.unwrap();
        sock.flush().await.unwrap();
        let mut response = String::new();
        sock.read_to_string(&mut response).await.unwrap();
        response
    }

    async fn send_vault_credential_request(
        proxy: SocketAddr,
        grant: &str,
        method: &str,
        path: &str,
        provider: Option<&str>,
        body: &str,
    ) -> String {
        let mut request = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\n{GRANT_HEADER}: {grant}\r\n"
        );
        if let Some(provider) = provider {
            request.push_str(&format!("{PROVIDER_HEADER}: {provider}\r\n"));
        }
        request.push_str(&format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ));
        send_raw_proxy_request(proxy, &request).await
    }

    fn response_json(response: &str) -> serde_json::Value {
        let (_, body) = response.split_once("\r\n\r\n").expect("HTTP response body");
        serde_json::from_str(body).expect("valid JSON response")
    }

    #[tokio::test]
    async fn vault_credential_and_refresh_routes_cannot_cross_provider_grant_scope() {
        let signer = TenantGrantSigner::new(SecretString::new("proxy-provider-scope-key"));
        let vault = TenantSecretVault::new();
        let tenant = TenantId::remote("provider-scope-tenant").unwrap();
        vault.insert(
            &tenant,
            "anthropic",
            SecretString::new("ANTHROPIC_SCOPE_CANARY"),
        );
        vault.insert(&tenant, "openai", SecretString::new("OPENAI_SCOPE_CANARY"));
        vault.insert(
            &tenant,
            "openai#2",
            SecretString::new("OPENAI_ALTERNATE_SCOPE_CANARY"),
        );
        let proxy = AuthProxyServer::start(
            "127.0.0.1:0".parse().unwrap(),
            "127.0.0.1:1".parse().unwrap(),
            signer.clone(),
            vault,
        )
        .await
        .unwrap();
        let anthropic_grant = signer.issue(&tenant, "anthropic", 60);

        let cross_provider_get = send_vault_credential_request(
            proxy.addr(),
            anthropic_grant.expose(),
            "GET",
            "/v1/vault/credential",
            Some("openai"),
            "",
        )
        .await;
        assert!(cross_provider_get.starts_with("HTTP/1.1 403"), "{cross_provider_get}");
        assert!(!cross_provider_get.contains("OPENAI_SCOPE_CANARY"));

        let refresh_body = serde_json::json!({"rejected_secret":"OPENAI_SCOPE_CANARY"}).to_string();
        let cross_provider_refresh = send_vault_credential_request(
            proxy.addr(),
            anthropic_grant.expose(),
            "POST",
            "/v1/vault/credential/refresh",
            Some("openai"),
            &refresh_body,
        )
        .await;
        assert!(
            cross_provider_refresh.starts_with("HTTP/1.1 403"),
            "{cross_provider_refresh}"
        );
        assert!(!cross_provider_refresh.contains("OPENAI_SCOPE_CANARY"));

        // A matching provider header and an omitted header both resolve only
        // the provider bound into the signed grant.
        for requested_provider in [Some("anthropic"), None] {
            let response = send_vault_credential_request(
                proxy.addr(),
                anthropic_grant.expose(),
                "GET",
                "/v1/vault/credential",
                requested_provider,
                "",
            )
            .await;
            assert!(response.starts_with("HTTP/1.1 200"), "{response}");
            assert_eq!(
                response_json(&response)["secret"],
                "ANTHROPIC_SCOPE_CANARY"
            );
        }

        // Legitimate alternate account slots remain usable within one signed
        // provider family; the grant is not narrowed to only the primary slot.
        let openai_grant = signer.issue(&tenant, "openai", 60);
        let alternate = send_vault_credential_request(
            proxy.addr(),
            openai_grant.expose(),
            "GET",
            "/v1/vault/credential",
            Some("openai#2"),
            "",
        )
        .await;
        assert!(alternate.starts_with("HTTP/1.1 200"), "{alternate}");
        assert_eq!(
            response_json(&alternate)["secret"],
            "OPENAI_ALTERNATE_SCOPE_CANARY"
        );
    }

    #[tokio::test]
    async fn unauthenticated_request_is_rejected_before_reading_body_or_connecting_upstream() {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream.local_addr().unwrap();
        let signer = TenantGrantSigner::new(SecretString::new("proxy-early-auth-test-key"));
        let proxy = AuthProxyServer::start(
            "127.0.0.1:0".parse().unwrap(),
            upstream_addr,
            signer,
            TenantSecretVault::new(),
        )
        .await
        .unwrap();

        let mut client = TcpStream::connect(proxy.addr()).await.unwrap();
        client
            .write_all(
                b"POST /v1/messages HTTP/1.1\\r\\nHost: localhost\\r\\nContent-Length: 1024\\r\\nConnection: close\\r\\n\\r\\n",
            )
            .await
            .unwrap();
        client.flush().await.unwrap();

        let mut response = Vec::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            client.read_to_end(&mut response),
        )
        .await
        .expect("proxy must reject before waiting for the declared body")
        .unwrap();
        let response = String::from_utf8(response).unwrap();
        assert!(response.starts_with("HTTP/1.1 403"), "{response}");
        assert!(
            response.contains("missing tenant grant"),
            "unexpected unauthenticated response: {response}"
        );
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(100),
                upstream.accept()
            )
            .await
            .is_err(),
            "an unauthenticated request must never connect to the upstream"
        );
    }

    #[tokio::test]
    async fn ambiguous_or_oversized_http_framing_is_rejected_before_upstream_connect() {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream.local_addr().unwrap();
        let signer = TenantGrantSigner::new(SecretString::new("proxy-framing-test-key"));
        let tenant = TenantId::remote("framing-tenant").unwrap();
        let grant = signer.issue(&tenant, "anthropic", 60);
        let proxy = AuthProxyServer::start(
            "127.0.0.1:0".parse().unwrap(),
            upstream_addr,
            signer,
            TenantSecretVault::new(),
        )
        .await
        .unwrap();

        let requests = [
            (
                "HTTP/1.1 400",
                format!(
                    "POST /v1/messages HTTP/1.1\r\nHost: localhost\r\n{GRANT_HEADER}: {}\r\nContent-Length: 4\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n0\r\n\r\n",
                    grant.expose()
                ),
            ),
            (
                "HTTP/1.1 400",
                format!(
                    "POST /v1/messages HTTP/1.1\r\nHost: localhost\r\n{GRANT_HEADER}: {}\r\nContent-Length: nope\r\nConnection: close\r\n\r\n",
                    grant.expose()
                ),
            ),
            (
                "HTTP/1.1 400",
                format!(
                    "POST /v1/messages HTTP/1.1\r\nHost: localhost\r\n{GRANT_HEADER}: {}\r\nContent-Length: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    grant.expose()
                ),
            ),
            (
                "HTTP/1.1 400",
                format!(
                    "POST /v1/messages HTTP/1.1\r\nHost: localhost\r\n{GRANT_HEADER}: {}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                    grant.expose()
                ),
            ),
            (
                "HTTP/1.1 400",
                format!(
                    "POST /v1/messages HTTP/1.1\r\nHost: localhost\r\n{GRANT_HEADER}: {}\r\nContent-Length: 0\r\nConnection: Content-Length\r\n\r\n",
                    grant.expose()
                ),
            ),
            (
                "HTTP/1.1 413",
                format!(
                    "POST /v1/messages HTTP/1.1\r\nHost: localhost\r\n{GRANT_HEADER}: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    grant.expose(),
                    MAX_REQUEST_BODY_BYTES + 1
                ),
            ),
        ];

        for (expected_status, request) in requests {
            let response = send_raw_proxy_request(proxy.addr(), &request).await;
            assert!(response.starts_with(expected_status), "{response}");
        }

        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), upstream.accept())
                .await
                .is_err(),
            "malformed requests must not reach the upstream"
        );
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
}
