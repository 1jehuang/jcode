//! Reuse connections across status, History and replay reads, without putting
//! a network client on the UI thread or starting one in offline demo mode.
use anyhow::{Context, Result};
use std::{io::Read, sync::LazyLock, time::Duration};
use ureq::{
    Agent,
    http::{HeaderValue, StatusCode},
    tls::{RootCerts, TlsConfig},
};

#[derive(Debug)]
pub(super) struct MissingTranscript;

impl std::fmt::Display for MissingTranscript {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no saved transcript")
    }
}

impl std::error::Error for MissingTranscript {}

fn agent(https: bool) -> Agent {
    // Admin headers must not follow redirects. Keep HTTP direct even when
    // a proxy is configured for the remote dashboard.
    let config = Agent::config_builder()
        .max_redirects(0)
        .http_status_as_error(false);
    let config = if https {
        config.https_only(true).tls_config(
            TlsConfig::builder()
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
    } else {
        config.proxy(None)
    };
    config.build().new_agent()
}

struct ReadTimeouts {
    total: Duration,
    stall: Option<Duration>,
}

impl ReadTimeouts {
    // A multi-MiB fleet snapshot can take tens of seconds on a slow link.
    // Limit silence, not the whole transfer, to eight seconds. Still bound a
    // trickling response so a single poll cannot block all future refreshes.
    const STATUS: Self = Self {
        total: Duration::from_secs(60),
        stall: Some(Duration::from_secs(8)),
    };

    fn global(seconds: u64) -> Self {
        Self {
            total: Duration::from_secs(seconds),
            stall: None,
        }
    }
}

pub(super) fn admin_get(
    gateway_url: &str,
    admin_token: Option<&str>,
    path: &str,
    timeout_s: u64,
) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    read_into(
        gateway_url,
        admin_token,
        path,
        ReadTimeouts::global(timeout_s),
        &mut body,
    )?;
    Ok(body)
}

pub(super) fn fetch_status(
    gateway_url: &str,
    admin_token: Option<&str>,
    body: &mut Vec<u8>,
) -> Result<super::GatewayStatusSnapshot> {
    read_into(
        gateway_url,
        admin_token,
        "/v1/admin/status",
        ReadTimeouts::STATUS,
        body,
    )?;
    decode_status(body)
}

pub(super) fn decode_status(body: &[u8]) -> Result<super::GatewayStatusSnapshot> {
    // Validate once, not separately for every short string in the fleet.
    let text = std::str::from_utf8(body).context("gateway status is not UTF-8")?;
    Ok(serde_json::from_str(text)?)
}

/// The operator token grants access to every tenant's status, so never send it
/// over plaintext HTTP to a remote host. Loopback is exempt so local gateways
/// and `--gateway 127.0.0.1:8788` keep working without TLS.
pub(super) fn ensure_admin_token_transport(gateway_url: &str) -> Result<()> {
    if gateway_url.starts_with("https://") {
        return Ok(());
    }
    let rest = gateway_url.strip_prefix("http://").unwrap_or(gateway_url);
    let authority = rest.split('/').next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = match host_port.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(v6),
        None => host_port.split(':').next().unwrap_or(host_port),
    };
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
    if loopback {
        Ok(())
    } else {
        anyhow::bail!(
            "refusing to send the admin token over plaintext HTTP to {host}; use https:// or a loopback gateway"
        )
    }
}

/// Mutations are explicit and one-shot. Do not forward credentials through a
/// redirect or include an arbitrary server error body in the operator's shell.
pub(super) fn update_resolution(base: &str, token: &str, update: &serde_json::Value) -> Result<()> {
    let base = base.trim_end_matches('/');
    ensure_admin_token_transport(base)?;
    let url = format!("{base}/v1/admin/error-resolution");
    let mut header = HeaderValue::from_str(token).context("invalid admin header")?;
    header.set_sensitive(true);
    let mut response = agent(base.starts_with("https://"))
        .post(url)
        .header(jcode_serverless::gateway::ADMIN_TOKEN_HEADER, header)
        .header("content-type", "application/json")
        .config()
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .send(serde_json::to_vec(update)?)
        .context("save unconfirmed, check --errors before retrying")?;
    match response.status() {
        StatusCode::OK => {
            let reply = response
                .body_mut()
                .with_config()
                .limit(1024)
                .read_to_vec()
                .context("save unconfirmed, check --errors before retrying")?;
            anyhow::ensure!(
                serde_json::from_slice::<serde_json::Value>(&reply).is_ok_and(|v| v["ok"] == true),
                "update not confirmed, check --errors"
            );
            Ok(())
        }
        StatusCode::CONFLICT => anyhow::bail!("error or resolution changed, refresh --errors"),
        StatusCode::BAD_REQUEST => {
            anyhow::bail!("invalid resolution: use a short, single-line fix without credentials")
        }
        code => anyhow::bail!("resolution not confirmed ({code}), check --errors"),
    }
}

fn read_into(
    gateway_url: &str,
    admin_token: Option<&str>,
    path: &str,
    timeouts: ReadTimeouts,
    body: &mut Vec<u8>,
) -> Result<()> {
    static HTTPS: LazyLock<Agent> = LazyLock::new(|| agent(true));
    static HTTP: LazyLock<Agent> = LazyLock::new(|| agent(false));
    let base = gateway_url.trim_end_matches('/');
    if admin_token.is_some() {
        ensure_admin_token_transport(base)?;
    }
    let mut request = if base.starts_with("https://") {
        HTTPS.get(format!("{base}{path}"))
    } else {
        let addr = base.strip_prefix("http://").unwrap_or(base);
        anyhow::ensure!(!addr.contains("://"), "expected an HTTP or HTTPS gateway");
        HTTP.get(format!("http://{addr}{path}"))
    };
    if let Some(token) = admin_token {
        let mut value = HeaderValue::from_str(token).context("invalid admin header")?;
        value.set_sensitive(true);
        request = request.header(jcode_serverless::gateway::ADMIN_TOKEN_HEADER, value);
    }
    let mut response = request
        .config()
        .timeout_global(Some(timeouts.total))
        .timeout_resolve(timeouts.stall)
        .timeout_connect(timeouts.stall)
        .timeout_send_request(timeouts.stall)
        .timeout_per_read(timeouts.stall)
        .build()
        .call()?;
    let status = response.status();
    // Large fleets and replay files can exceed read_to_vec's 10 MB limit.
    // Bound just the speculative reservation, not the response size.
    body.clear();
    if let Some(len) = response.body().content_length() {
        body.reserve(len.min(8 * 1024 * 1024) as usize);
    }
    response.body_mut().as_reader().read_to_end(body)?;
    if status != StatusCode::OK {
        let message = String::from_utf8_lossy(body);
        if status == StatusCode::NOT_FOUND && message.trim() == "no saved transcript" {
            return Err(MissingTranscript.into());
        }
        anyhow::bail!("gateway returned {status} {}", message.trim());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    #[test]
    fn status_preserves_unicode_and_escapes_and_rejects_incomplete_reads() {
        let mut status = crate::demo_snapshot();
        status.session_usage[0].last_prompt = Some("界\n\"🧑‍🚀\"".into());
        let mut body = serde_json::to_vec(&status).unwrap();
        let decoded = decode_status(&body).unwrap();
        assert_eq!(decoded.session_usage, status.session_usage);
        assert!(decode_status(&body[..body.len() - 1]).is_err());
        body.push(b'!');
        assert!(decode_status(&body).is_err());
        body.pop();
        let start = body.iter().position(|b| !b.is_ascii()).unwrap();
        body[start] = 0xff;
        assert!(decode_status(&body).is_err());
    }

    // Scale the real deadlines down so the slow-link regression doesn't add
    // a minute to the test suite. The server feeds one snapshot in six parts.
    fn paced_status(timeouts: ReadTimeouts, pause: Duration) -> Result<Vec<u8>> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let host = listener.local_addr()?;
        let payload = serde_json::to_vec(&crate::demo_snapshot())?;
        let server = std::thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut socket = BufReader::new(socket);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert_ne!(socket.read_line(&mut headers).unwrap(), 0);
            }
            let stream = socket.get_mut();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                payload.len()
            )
            .unwrap();
            for (i, part) in payload.chunks(payload.len().div_ceil(6)).enumerate() {
                if i != 0 {
                    std::thread::sleep(pause);
                }
                if stream.write_all(part).is_err() {
                    break; // The client closed after a timeout.
                }
            }
        });
        let mut body = Vec::new();
        let read = read_into(
            &host.to_string(),
            None,
            "/v1/admin/status",
            timeouts,
            &mut body,
        );
        server.join().unwrap();
        read?;
        Ok(body)
    }

    #[test]
    fn status_can_keep_making_progress_past_the_stall_deadline() {
        let timeouts = ReadTimeouts {
            total: ReadTimeouts::STATUS.total / 16,
            stall: ReadTimeouts::STATUS.stall.map(|t| t / 16),
        };
        // 750ms in total, but no individual gap exceeds 500ms.
        let body = paced_status(timeouts, Duration::from_millis(150)).unwrap();
        decode_status(&body).unwrap();
    }

    #[test]
    fn stalled_and_trickling_status_reads_are_both_bounded() {
        for (total, stall, reason) in [(2000, 150, "per read"), (350, 1000, "global")] {
            let timeouts = ReadTimeouts {
                total: Duration::from_millis(total),
                stall: Some(Duration::from_millis(stall)),
            };
            let err = paced_status(timeouts, Duration::from_millis(250)).unwrap_err();
            assert!(err.to_string().contains(reason), "{err:#}");
        }
    }

    #[test]
    fn one_connection_serves_distinct_requests_and_replaces_the_read_buffer() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let host = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            // Accept only once. Reconnecting instead of reusing the socket fails the test.
            let (socket, _) = listener.accept().unwrap();
            drop(listener);
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut socket = BufReader::new(socket);
            for (path, marker, response) in [
                ("/first", true, "Content-Length: 5\r\n\r\nfirst"),
                (
                    "/next",
                    false,
                    "Transfer-Encoding: chunked\r\n\r\n2\r\n[]\r\n0\r\n\r\n",
                ),
            ] {
                let mut headers = String::new();
                while !headers.ends_with("\r\n\r\n") {
                    assert_ne!(socket.read_line(&mut headers).unwrap(), 0);
                }
                assert!(headers.starts_with(&format!("GET {path} HTTP/1.1\r\n")));
                assert_eq!(headers.contains("test-marker"), marker);
                write!(socket.get_mut(), "HTTP/1.1 200 OK\r\n{response}").unwrap();
            }
        });
        let mut body = Vec::with_capacity(256);
        let allocation = body.as_ptr();
        read_into(
            &format!("http://{host}/"),
            Some("test-marker"),
            "/first",
            ReadTimeouts::global(3),
            &mut body,
        )
        .unwrap();
        assert_eq!(body, b"first");
        read_into(
            &host.to_string(),
            None,
            "/next",
            ReadTimeouts::global(3),
            &mut body,
        )
        .unwrap();
        assert_eq!(body, b"[]");
        assert_eq!(body.as_ptr(), allocation);
        server.join().unwrap();
    }

    #[test]
    fn only_an_explicit_missing_transcript_is_recoverable() {
        for status in ["404 Not Found", "403 Forbidden", "302 Found"] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let host = listener.local_addr().unwrap();
            let server = std::thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(&socket);
                let mut headers = String::new();
                while !headers.ends_with("\r\n\r\n") {
                    assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
                }
                let body = "no saved transcript";
                write!(socket, "HTTP/1.1 {status}\r\nLocation: /elsewhere\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
            });
            let err = admin_get(&host.to_string(), None, "/test", 3).unwrap_err();
            server.join().unwrap();
            assert_eq!(err.is::<MissingTranscript>(), status.starts_with("404"));
            if !err.is::<MissingTranscript>() {
                assert!(err.to_string().contains(status), "{err}");
            }
        }
    }
}
