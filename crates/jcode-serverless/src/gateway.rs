//! Authenticated multi-tenant HTTP gateway for Serverless Jcode.
//!
//! Verifies `X-Jcode-Tenant-Grant` on every request, constructs a scoped
//! [`TenantContext`] + [`TenantStore`], and serves strictly tenant-isolated
//! session state (`/v1/sessions/<id>`) plus `/health`.

use crate::auth_proxy::{GRANT_HEADER, TenantGrantSigner};
use crate::{SecretString, TenantContext, TenantId};
use anyhow::Result;
use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

pub const WORKER_UPGRADE_PROTOCOL: &str = "jcode-exec-worker";
pub const WORKDIR_HEADER: &str = "x-jcode-workdir";

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct TurnRequest {
    pub prompt: String,
    #[serde(default = "default_provider")]
    pub provider: String,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct TurnResult {
    pub response: String,
}

pub type TurnExecutor = Arc<
    dyn Fn(
            TenantContext,
            String,
            TurnRequest,
        ) -> Pin<Box<dyn Future<Output = Result<TurnResult>> + Send>>
        + Send
        + Sync,
>;

pub type WorkerAttachHandler = Arc<
    dyn Fn(
            TenantContext,
            String,
            TcpStream,
            Option<String>,
        ) -> Pin<Box<dyn Future<Output = ()> + Send>>
        + Send
        + Sync,
>;

#[derive(Clone, Default)]
pub struct GatewayHandlers {
    pub turn_executor: Option<TurnExecutor>,
    pub worker_attach: Option<WorkerAttachHandler>,
}

pub struct ServerlessGateway {
    addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl ServerlessGateway {
    pub async fn start(
        bind_addr: SocketAddr,
        storage_root: PathBuf,
        proxy_endpoint: String,
        signer: TenantGrantSigner,
    ) -> Result<Self> {
        Self::start_with_handlers(
            bind_addr,
            storage_root,
            proxy_endpoint,
            signer,
            GatewayHandlers::default(),
        )
        .await
    }

    pub async fn start_with_handlers(
        bind_addr: SocketAddr,
        storage_root: PathBuf,
        proxy_endpoint: String,
        signer: TenantGrantSigner,
        handlers: GatewayHandlers,
    ) -> Result<Self> {
        let listener = TcpListener::bind(bind_addr).await?;
        let addr = listener.local_addr()?;
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let storage_root = storage_root.clone();
                let proxy_endpoint = proxy_endpoint.clone();
                let signer = signer.clone();
                let handlers = handlers.clone();
                tokio::spawn(async move {
                    let _ = handle_request(stream, storage_root, proxy_endpoint, signer, handlers).await;
                });
            }
        });
        Ok(Self { addr, task })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }
}

impl Drop for ServerlessGateway {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn respond(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) -> Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await?;
    Ok(())
}

fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

async fn handle_request(
    mut stream: TcpStream,
    storage_root: PathBuf,
    proxy_endpoint: String,
    signer: TenantGrantSigner,
    handlers: GatewayHandlers,
) -> Result<()> {
    let mut reader = BufReader::new(&mut stream);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).await? == 0 {
        return Ok(());
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");

    let mut grant_token: Option<String> = None;
    let mut upgrade_proto: Option<String> = None;
    let mut workdir_header: Option<String> = None;
    let mut content_length: usize = 0;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if key == GRANT_HEADER {
                grant_token = Some(val.to_string());
            } else if key == "upgrade" {
                upgrade_proto = Some(val.to_string());
            } else if key == WORKDIR_HEADER {
                workdir_header = Some(val.to_string());
            } else if key == "content-length" {
                content_length = val.parse().unwrap_or(0);
            }
        }
    }
    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        reader.read_exact(&mut body).await?;
    }
    drop(reader);

    if method == "GET" && path == "/health" {
        return respond(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#).await;
    }

    let Some(token) = grant_token else {
        return respond(&mut stream, "401 Unauthorized", "text/plain", b"missing tenant grant").await;
    };
    let Ok((tenant_key, _provider)) = signer.verify(&token) else {
        return respond(&mut stream, "403 Forbidden", "text/plain", b"invalid tenant grant").await;
    };
    let Ok(tenant_id) = TenantId::remote(tenant_key) else {
        return respond(&mut stream, "403 Forbidden", "text/plain", b"invalid tenant id").await;
    };
    let Ok(ctx) = TenantContext::remote(
        tenant_id,
        &storage_root,
        proxy_endpoint,
        SecretString::new(token),
    ) else {
        return respond(&mut stream, "500 Internal Server Error", "text/plain", b"store error").await;
    };

    if let Some(rest) = path.strip_prefix("/v1/sessions/") {
        if let Some(session_id) = rest.strip_suffix("/worker") {
            if method != "POST" {
                return respond(&mut stream, "405 Method Not Allowed", "text/plain", b"method not allowed").await;
            }
            if !valid_session_id(session_id) {
                return respond(&mut stream, "400 Bad Request", "text/plain", b"invalid session id").await;
            }
            if upgrade_proto.as_deref() != Some(WORKER_UPGRADE_PROTOCOL) {
                return respond(&mut stream, "426 Upgrade Required", "text/plain", b"expected Upgrade: jcode-exec-worker").await;
            }
            let Some(attach) = handlers.worker_attach else {
                return respond(&mut stream, "501 Not Implemented", "text/plain", b"worker attach handler not configured").await;
            };
            let switch_resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: {WORKER_UPGRADE_PROTOCOL}\r\nConnection: Upgrade\r\n\r\n"
            );
            stream.write_all(switch_resp.as_bytes()).await?;
            stream.flush().await?;
            attach(ctx, session_id.to_string(), stream, workdir_header).await;
            return Ok(());
        }
        if let Some(session_id) = rest.strip_suffix("/turn") {
            if method != "POST" {
                return respond(&mut stream, "405 Method Not Allowed", "text/plain", b"method not allowed").await;
            }
            if !valid_session_id(session_id) {
                return respond(&mut stream, "400 Bad Request", "text/plain", b"invalid session id").await;
            }
            return handle_live_turn(&mut stream, &ctx, session_id, &body, handlers.turn_executor).await;
        }
        let session_id = rest;
        if !valid_session_id(session_id) {
            return respond(&mut stream, "400 Bad Request", "text/plain", b"invalid session id").await;
        }
        let rel = format!("sessions/{session_id}.json");
        match method {
            "PUT" => match ctx.store.write_scoped(&rel, &body) {
                Ok(_) => return respond(&mut stream, "200 OK", "application/json", br#"{"saved":true}"#).await,
                Err(_) => return respond(&mut stream, "500 Internal Server Error", "text/plain", b"write failed").await,
            },
            "GET" => match ctx.store.read_scoped(&rel) {
                Ok(data) => return respond(&mut stream, "200 OK", "application/json", &data).await,
                Err(_) => return respond(&mut stream, "404 Not Found", "text/plain", b"not found").await,
            },
            _ => return respond(&mut stream, "405 Method Not Allowed", "text/plain", b"method not allowed").await,
        }
    }

    respond(&mut stream, "404 Not Found", "text/plain", b"not found").await
}

fn default_provider() -> String {
    "anthropic".to_string()
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct StoredTranscript {
    turns: Vec<StoredTurn>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct StoredTurn {
    prompt: String,
    response: String,
}

async fn handle_live_turn(
    stream: &mut TcpStream,
    ctx: &TenantContext,
    session_id: &str,
    body: &[u8],
    turn_executor: Option<TurnExecutor>,
) -> Result<()> {
    let Ok(req) = serde_json::from_slice::<TurnRequest>(body) else {
        return respond(stream, "400 Bad Request", "text/plain", b"invalid turn json").await;
    };

    let resp_body = if let Some(executor) = turn_executor {
        match executor(ctx.clone(), session_id.to_string(), req.clone()).await {
            Ok(result) => result.response,
            Err(err) => {
                let msg = format!("turn execution failed: {err}");
                return respond(stream, "502 Bad Gateway", "text/plain", msg.as_bytes()).await;
            }
        }
    } else {
        let crate::CredentialTransport::AuthProxy { endpoint, grant } = &ctx.transport else {
            return respond(stream, "500 Internal Server Error", "text/plain", b"missing auth proxy transport").await;
        };
        let proxy_addr = endpoint
            .strip_prefix("http://")
            .unwrap_or(endpoint.as_str());
        let Ok(mut proxy_sock) = TcpStream::connect(proxy_addr).await else {
            return respond(stream, "502 Bad Gateway", "text/plain", b"auth proxy unreachable").await;
        };

        let upstream_body = serde_json::json!({ "prompt": req.prompt }).to_string();
        let http_req = format!(
            "POST /v1/messages HTTP/1.1\r\nHost: {proxy_addr}\r\n{}: {}\r\n{}: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            GRANT_HEADER,
            grant.expose(),
            crate::auth_proxy::PROVIDER_HEADER,
            req.provider,
            upstream_body.len(),
            upstream_body
        );
        proxy_sock.write_all(http_req.as_bytes()).await?;
        proxy_sock.flush().await?;
        let mut raw_resp = String::new();
        proxy_sock.read_to_string(&mut raw_resp).await?;

        let (head, resp_body) = raw_resp
            .split_once("\r\n\r\n")
            .unwrap_or((raw_resp.as_str(), ""));
        if !head.starts_with("HTTP/1.1 200") {
            return respond(stream, "502 Bad Gateway", "text/plain", resp_body.as_bytes()).await;
        }
        resp_body.to_string()
    };

    let rel = format!("sessions/{session_id}.json");
    let mut transcript: StoredTranscript = ctx
        .store
        .read_scoped(&rel)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    transcript.turns.push(StoredTurn {
        prompt: req.prompt,
        response: resp_body.clone(),
    });
    let serialized = serde_json::to_vec(&transcript)?;
    ctx.store.write_scoped(&rel, &serialized)?;

    let out = serde_json::json!({
        "session_id": session_id,
        "tenant_id": ctx.tenant_id.as_key(),
        "response": resp_body,
        "turn_count": transcript.turns.len(),
    })
    .to_string();
    respond(stream, "200 OK", "application/json", out.as_bytes()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn http_call(addr: SocketAddr, method: &str, path: &str, grant: Option<&str>, body: &str) -> String {
        let mut sock = TcpStream::connect(addr).await.unwrap();
        let mut req = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\n");
        if let Some(g) = grant {
            req.push_str(&format!("{GRANT_HEADER}: {g}\r\n"));
        }
        req.push_str(&format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ));
        sock.write_all(req.as_bytes()).await.unwrap();
        sock.flush().await.unwrap();
        let mut resp = String::new();
        sock.read_to_string(&mut resp).await.unwrap();
        resp
    }

    #[tokio::test]
    async fn gateway_isolates_tenant_sessions_and_rejects_unauthenticated() {
        let dir = tempfile::tempdir().unwrap();
        let signer = TenantGrantSigner::new(SecretString::new("gateway-test-key"));
        let gw = ServerlessGateway::start(
            "127.0.0.1:0".parse().unwrap(),
            dir.path().to_path_buf(),
            "http://127.0.0.1:8787".to_string(),
            signer.clone(),
        )
        .await
        .unwrap();

        let health = http_call(gw.addr(), "GET", "/health", None, "").await;
        assert!(health.contains("200 OK") && health.contains(r#"{"ok":true}"#), "{health}");

        let unauth = http_call(gw.addr(), "GET", "/v1/sessions/s1", None, "").await;
        assert!(unauth.contains("401 Unauthorized"), "{unauth}");

        let grant_a = signer.issue(&TenantId::remote("tenant-a").unwrap(), "gateway", 60);
        let grant_b = signer.issue(&TenantId::remote("tenant-b").unwrap(), "gateway", 60);

        let put_a = http_call(gw.addr(), "PUT", "/v1/sessions/s1", Some(grant_a.expose()), r#"{"secret":"A"}"#).await;
        assert!(put_a.contains("200 OK"), "{put_a}");

        // Tenant A sees its own session; Tenant B gets 404 for the same session ID.
        let get_a = http_call(gw.addr(), "GET", "/v1/sessions/s1", Some(grant_a.expose()), "").await;
        assert!(get_a.contains("200 OK") && get_a.contains(r#"{"secret":"A"}"#), "{get_a}");

        let get_b = http_call(gw.addr(), "GET", "/v1/sessions/s1", Some(grant_b.expose()), "").await;
        assert!(get_b.contains("404 Not Found") && !get_b.contains(r#"{"secret":"A"}"#), "{get_b}");
    }

    #[tokio::test]
    async fn gateway_executes_live_turns_through_auth_proxy_with_zero_cross_tenant_leakage() {
        use crate::auth_proxy::{AuthProxyServer, TenantSecretVault};

        // 1. Mock upstream LLM server returning the Authorization header + prompt it saw.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = listener.local_addr().unwrap();
        let _upstream = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut reader = BufReader::new(&mut sock);
                    let mut auth = String::new();
                    let mut cl = 0usize;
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
                                cl = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    let mut body = vec![0u8; cl];
                    if cl > 0 {
                        let _ = reader.read_exact(&mut body).await;
                    }
                    drop(reader);
                    let reply = format!("upstream_auth={auth}|body={}", String::from_utf8_lossy(&body));
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                        reply.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.flush().await;
                });
            }
        });

        // 2. AuthProxy holds tenant secrets; ServerlessGateway holds ZERO secrets.
        let signer = TenantGrantSigner::new(SecretString::new("e2e-signing-key"));
        let vault = TenantSecretVault::new();
        let tenant_a = TenantId::remote("tenant-a").unwrap();
        let tenant_b = TenantId::remote("tenant-b").unwrap();
        vault.insert(&tenant_a, "anthropic", SecretString::new("LIVE_KEY_A"));
        vault.insert(&tenant_b, "anthropic", SecretString::new("LIVE_KEY_B"));

        let proxy = AuthProxyServer::start(
            "127.0.0.1:0".parse().unwrap(),
            upstream_addr,
            signer.clone(),
            vault,
        )
        .await
        .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let gw = ServerlessGateway::start(
            "127.0.0.1:0".parse().unwrap(),
            dir.path().to_path_buf(),
            format!("http://{}", proxy.addr()),
            signer.clone(),
        )
        .await
        .unwrap();

        let grant_a = signer.issue(&tenant_a, "anthropic", 60);
        let grant_b = signer.issue(&tenant_b, "anthropic", 60);

        // 3. Fire concurrent live turns for Tenant A and Tenant B on the same session ID.
        let (turn_a, turn_b) = tokio::join!(
            http_call(
                gw.addr(),
                "POST",
                "/v1/sessions/s1/turn",
                Some(grant_a.expose()),
                r#"{"prompt":"hello from A","provider":"anthropic"}"#,
            ),
            http_call(
                gw.addr(),
                "POST",
                "/v1/sessions/s1/turn",
                Some(grant_b.expose()),
                r#"{"prompt":"hello from B","provider":"anthropic"}"#,
            ),
        );

        assert!(turn_a.contains("200 OK") && turn_a.contains("Bearer LIVE_KEY_A"), "{turn_a}");
        assert!(!turn_a.contains("LIVE_KEY_B") && !turn_a.contains("hello from B"), "{turn_a}");

        assert!(turn_b.contains("200 OK") && turn_b.contains("Bearer LIVE_KEY_B"), "{turn_b}");
        assert!(!turn_b.contains("LIVE_KEY_A") && !turn_b.contains("hello from A"), "{turn_b}");

        // 4. Verify persisted transcripts in TenantStore are strictly isolated.
        let saved_a = http_call(gw.addr(), "GET", "/v1/sessions/s1", Some(grant_a.expose()), "").await;
        assert!(saved_a.contains("hello from A") && !saved_a.contains("hello from B"), "{saved_a}");

        let saved_b = http_call(gw.addr(), "GET", "/v1/sessions/s1", Some(grant_b.expose()), "").await;
        assert!(saved_b.contains("hello from B") && !saved_b.contains("hello from A"), "{saved_b}");
    }
}
