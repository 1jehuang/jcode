//! Authenticated multi-tenant HTTP gateway for Serverless Jcode.
//!
//! Verifies `X-Jcode-Tenant-Grant` on every request, constructs a scoped
//! [`TenantContext`] + [`TenantStore`], and serves strictly tenant-isolated
//! session state (`/v1/sessions/<id>`) plus `/health`.

use crate::auth_proxy::{GRANT_HEADER, TenantGrantSigner};
use crate::{SecretString, TenantContext, TenantId};
use anyhow::Result;
use std::net::SocketAddr;
use std::path::PathBuf;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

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
        let listener = TcpListener::bind(bind_addr).await?;
        let addr = listener.local_addr()?;
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let storage_root = storage_root.clone();
                let proxy_endpoint = proxy_endpoint.clone();
                let signer = signer.clone();
                tokio::spawn(async move {
                    let _ = handle_request(stream, storage_root, proxy_endpoint, signer).await;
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

    if let Some(session_id) = path.strip_prefix("/v1/sessions/") {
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
}
