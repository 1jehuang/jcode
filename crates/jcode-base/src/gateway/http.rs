//! Purpose: Handle bounded gateway health and pairing requests with durable acknowledgements.
//! Invariants: Pairing success is acknowledged only after registry persistence succeeds.
//! Outbound module/file tree:
//! crates/jcode-base/src/gateway/http.rs
//! ├── crates/jcode-base/src/gateway/authority.rs
//! ├── crates/jcode-base/src/gateway/config.rs
//! ├── crates/jcode-base/src/gateway/registry.rs
//! ├── crates/jcode-base/src/logging.rs
//! ├── external: jcode-build-meta [runtime]
//! ├── external: serde_json [runtime]
//! └── external: tokio [runtime]
//! Inbound consuming file tree:
//! crates/jcode-base/src/gateway/http.rs
//! └── crates/jcode-base/src/gateway.rs
use super::{authority::Authority, config::default_client_working_dir};
use anyhow::Result;
use std::net::SocketAddr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(super) fn find_header_end(data: &[u8]) -> Option<usize> {
    data.windows(4).position(|w| w == b"\r\n\r\n")
}
fn response(status: u16, reason: &str, body: &str) -> Vec<u8> {
    format!("HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Headers: Content-Type, Authorization\r\n\r\n{body}", body.len()).into_bytes()
}
pub(super) async fn handle_http(
    mut stream: tokio::net::TcpStream,
    _peer: SocketAddr,
    authority: Authority,
) -> Result<()> {
    let mut bytes = Vec::new();
    let end = loop {
        let mut chunk = [0; 4096];
        let n = stream.read(&mut chunk).await?;
        anyhow::ensure!(n > 0, "HTTP connection closed before headers");
        bytes.extend_from_slice(&chunk[..n]);
        if let Some(end) = find_header_end(&bytes) {
            break end;
        }
        anyhow::ensure!(bytes.len() <= 65536, "HTTP headers too large");
    };
    let headers = String::from_utf8_lossy(&bytes[..end]).to_string();
    let length = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    anyhow::ensure!(length <= 1024 * 1024, "HTTP body too large");
    while bytes.len() < end + 4 + length {
        let mut chunk = [0; 4096];
        let n = stream.read(&mut chunk).await?;
        anyhow::ensure!(n > 0, "HTTP body incomplete");
        bytes.extend_from_slice(&chunk[..n]);
    }
    let mut parts = headers.lines().next().unwrap_or("").split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("").split('?').next().unwrap_or("");
    let reply = match (method, path) {
        ("GET", "/health") => response(200, "OK", &serde_json::json!({"status":"ok", "version":jcode_build_meta::version(), "gateway":true, "working_dir":default_client_working_dir()}).to_string()),
        ("POST", "/pair") => pair(&bytes[end+4..end+4+length], &authority),
        ("OPTIONS", _) => b"HTTP/1.1 204 No Content\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, POST, OPTIONS\r\nAccess-Control-Allow-Headers: Content-Type, Authorization\r\nAccess-Control-Max-Age: 86400\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
        _ => response(404, "Not Found", "{\"error\":\"Not found\"}"),
    };
    stream.write_all(&reply).await?;
    stream.shutdown().await?;
    Ok(())
}
fn pair(body: &[u8], authority: &Authority) -> Vec<u8> {
    #[derive(serde::Deserialize)]
    struct Pair {
        code: String,
        device_id: String,
        device_name: String,
        apns_token: Option<String>,
    }
    let request: Pair = match serde_json::from_slice(body) {
        Ok(request) => request,
        Err(_) => return response(400, "Bad Request", "{\"error\":\"Invalid JSON\"}"),
    };
    match authority.update(|registry| {
        anyhow::ensure!(registry.validate_code(&request.code), "Invalid or expired pairing code");
        Ok(registry.pair_device(request.device_id, request.device_name, request.apns_token))
    }) {
        Ok(token) => response(200, "OK", &serde_json::json!({"token":token, "server_name":"jcode", "server_version":jcode_build_meta::version(), "working_dir":default_client_working_dir()}).to_string()),
        Err(error) if error.to_string() == "Invalid or expired pairing code" => response(401, "Unauthorized", "{\"error\":\"Invalid or expired pairing code\"}"),
        Err(error) => {
            crate::logging::warn(&format!("Gateway pairing persistence failed: {error}"));
            response(503, "Unavailable", "{\"error\":\"Pairing could not be persisted\"}")
        }
    }
}
