//! Stateless mobile OAuth broker. Only the application secret lives here.
//! PKCE, state, the signed-in account and long-lived user grants stay on the
//! phone. Never send GitHub's raw response, OAuth errors or codes to telemetry.
use super::{AccountVerifier, SecretString, TenantId};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::{io::AsyncWriteExt, net::TcpStream, sync::Semaphore};
use zeroize::Zeroizing;

#[cfg(test)]
mod tests;

pub(super) const PREFIX: &str = "/v1/mobile/github/";
pub(super) const TOKEN: &str = "/v1/mobile/github/token";
const CONFIG: &str = "/v1/mobile/github/config";
const CALLBACK: &str = "/v1/mobile/github/callback";
const REDIRECT: &str = "https://runtime.jcode.sh/v1/mobile/github/callback";
const ISSUER: &str = "https://github.com/login/oauth";
const SIGN_IN: &str = "https://github.com/login/oauth/access_token";
const BAD: &str = "400 Bad Request";
const UNAVAILABLE: &str = "503 Service Unavailable";
const UNAUTHORIZED: &str = "401 Unauthorized";
const LIMIT: usize = 4096;

pub(super) struct Broker {
    client_id: String,
    secret: SecretString,
    http: reqwest::Client,
    slots: Semaphore,
    #[cfg(test)]
    upstream: std::net::SocketAddr,
}

impl Broker {
    /// Never read an application secret from a checkout, a tenant directory,
    /// an environment inherited by subprocesses, or a test runner.
    #[cfg(all(target_os = "linux", not(test)))]
    pub(super) fn from_host() -> Option<Arc<Self>> {
        use std::os::unix::fs::MetadataExt;
        let path = std::path::Path::new("/etc/jcode-mobile-github/oauth.json");
        let Ok(dir) = path.parent()?.symlink_metadata() else {
            return None;
        };
        let Ok(file) = path.symlink_metadata() else {
            return None;
        };
        if !dir.is_dir()
            || dir.uid() != 0
            || dir.mode() & 0o027 != 0
            || !file.is_file()
            || file.uid() != 0
            || file.mode() & 0o137 != 0
            || file.len() > LIMIT as u64
        {
            return None;
        }
        let Ok(bytes) = std::fs::read(path) else {
            return None;
        };
        Self::configured(&Zeroizing::new(bytes)).map(Arc::new)
    }

    #[cfg(any(not(target_os = "linux"), test))]
    pub(super) fn from_host() -> Option<Arc<Self>> {
        None
    }

    #[cfg(any(target_os = "linux", test))]
    fn configured(bytes: &[u8]) -> Option<Self> {
        use std::time::Duration;

        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Credentials<'a> {
            client_id: &'a str,
            client_secret: &'a str,
        }
        let Ok(cfg) = serde_json::from_slice::<Credentials>(bytes) else {
            return None;
        };
        if !(10..=64).contains(&cfg.client_id.len())
            || !cfg.client_id.bytes().all(|b| b.is_ascii_alphanumeric())
            || !(32..=256).contains(&cfg.client_secret.len())
            || !url_safe(cfg.client_secret)
        {
            return None;
        }
        let Ok(http) = reqwest::Client::builder()
            .no_proxy()
            .https_only(!cfg!(test))
            .redirect(reqwest::redirect::Policy::none())
            // Both authorization codes and refresh tokens are single-use.
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(10))
            .build()
        else {
            super::oplog::log("gateway mobile OAuth client unavailable");
            return None;
        };
        Some(Self {
            client_id: cfg.client_id.to_owned(),
            secret: SecretString::new(cfg.client_secret),
            http,
            slots: Semaphore::new(16),
            #[cfg(test)]
            upstream: ([127, 0, 0, 1], 0).into(),
        })
    }

    async fn exchange(&self, request: Request<'_>) -> Result<Zeroizing<Vec<u8>>, &'static str> {
        let mut fields = vec![
            ("client_id", self.client_id.as_str()),
            ("client_secret", self.secret.expose()),
        ];
        match request {
            Request::Authorize {
                code,
                code_verifier,
                ..
            } => fields.extend([
                ("code", code),
                ("redirect_uri", REDIRECT),
                ("code_verifier", code_verifier),
            ]),
            Request::Refresh { refresh_token, .. } => fields.extend([
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token),
            ]),
        }
        #[cfg(not(test))]
        let endpoint = SIGN_IN;
        #[cfg(test)]
        let endpoint = SIGN_IN.replace("https://github.com", &format!("http://{}", self.upstream));
        let mut response = self
            .http
            .post(endpoint)
            .header("Accept", "application/json")
            .header("Cache-Control", "no-store")
            .header("User-Agent", "Jcode-Mobile")
            .form(&fields)
            .send()
            .await
            .map_err(|_| UNAVAILABLE)?;
        // GitHub may encode an OAuth error in an HTTP 200. Treat service and
        // configuration failures as transient so devices keep their grants.
        if !matches!(response.status().as_u16(), 200 | 400 | 401) {
            return Err(UNAVAILABLE);
        }
        let mut bytes = Zeroizing::new(Vec::new());
        while let Some(chunk) = response.chunk().await.map_err(|_| UNAVAILABLE)? {
            if bytes.len() + chunk.len() > 16 * 1024 {
                return Err(UNAVAILABLE);
            }
            bytes.extend_from_slice(&chunk);
        }
        token_response(&bytes, response.status().is_success())
    }
}

fn url_safe(value: &str) -> bool {
    value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn token_kind(token: &str, prefix: &str) -> bool {
    token.strip_prefix(prefix).is_some_and(|tail| {
        (20..=1024).contains(&tail.len())
            && tail
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    })
}

pub(super) fn access_token(token: &str) -> bool {
    token_kind(token, "gho_")
}

fn valid_code(code: &str) -> bool {
    (8..=256).contains(&code.len()) && url_safe(code)
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Request<'a> {
    Authorize {
        client_id: &'a str,
        code: &'a str,
        code_verifier: &'a str,
    },
    Refresh {
        client_id: &'a str,
        refresh_token: &'a str,
    },
}

impl<'a> Request<'a> {
    fn parse(body: &'a [u8], expected: &str) -> Option<Self> {
        let Ok(request) = serde_json::from_slice::<Self>(body) else {
            return None;
        };
        let valid = match request {
            Self::Authorize {
                client_id,
                code,
                code_verifier,
            } => {
                client_id == expected
                    && valid_code(code)
                    && code_verifier.len() == 43
                    && url_safe(code_verifier)
            }
            Self::Refresh {
                client_id,
                refresh_token,
            } => client_id == expected && token_kind(refresh_token, "ghr_"),
        };
        valid.then_some(request)
    }
}

/// Return a strict allowlist, not the upstream payload. No app secret,
/// identifiers from a different grant, or provider error text may escape.
fn token_response(bytes: &[u8], success: bool) -> Result<Zeroizing<Vec<u8>>, &'static str> {
    #[derive(Deserialize)]
    struct Error<'a> {
        error: Option<&'a str>,
    }
    #[derive(Serialize, Deserialize)]
    struct Grant<'a> {
        access_token: &'a str,
        refresh_token: &'a str,
        token_type: &'a str,
        scope: &'a str,
        expires_in: u64,
        refresh_token_expires_in: u64,
    }
    let status: Error = serde_json::from_slice(bytes).map_err(|_| UNAVAILABLE)?;
    if let Some(error) = status.error {
        return Err(match error {
            "bad_verification_code" | "bad_refresh_token" | "invalid_grant" | "access_denied" => {
                BAD
            }
            _ => UNAVAILABLE,
        });
    }
    if !success {
        return Err(UNAVAILABLE);
    }
    let grant: Grant = serde_json::from_slice(bytes).map_err(|_| UNAVAILABLE)?;
    if !grant.token_type.eq_ignore_ascii_case("bearer")
        || !access_token(grant.access_token)
        || !token_kind(grant.refresh_token, "ghr_")
        || !(1..=31 * 86400).contains(&grant.expires_in)
        || !(1..=365 * 86400).contains(&grant.refresh_token_expires_in)
    {
        return Err(UNAVAILABLE);
    }
    let scopes: Vec<_> = grant
        .scope
        .split([',', ' '])
        .filter(|s| !s.is_empty())
        .collect();
    if !scopes.contains(&"repo")
        || !scopes.contains(&"workflow")
        || scopes
            .iter()
            .any(|s| !matches!(*s, "repo" | "workflow" | "offline_access"))
    {
        return Err(BAD);
    }
    serde_json::to_vec(&grant)
        .map(Zeroizing::new)
        .map_err(|_| UNAVAILABLE)
}

/// Only URL-safe opaque fields can enter Location. No arbitrary targets,
/// tokens, user-controlled messages or request headers are ever reflected.
fn mobile_redirect(query: &str) -> Option<String> {
    if query.len() > LIMIT {
        return None;
    }
    let (mut state, mut code, mut denied) = (None, None, false);
    let mut saw_issuer = false;
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=')?;
        match key {
            "state" if state.is_none() && value.len() == 43 && url_safe(value) => {
                state = Some(value)
            }
            "code" if code.is_none() && valid_code(value) => code = Some(value),
            // GitHub can include its RFC 9207 issuer on success or denial.
            // Decode only this metadata, never the opaque state or code.
            "iss" if !saw_issuer => {
                if !percent_encoding::percent_decode_str(value).eq(ISSUER.bytes()) {
                    return None;
                }
                saw_issuer = true;
            }
            "error" if !denied && value == "access_denied" => denied = true,
            "error_description" | "error_uri" => (),
            _ => return None,
        }
    }
    let state = state?;
    let result = match (denied, code) {
        (true, None) => "error=access_denied".to_owned(),
        (false, Some(code)) => format!("code={code}"),
        _ => return None,
    };
    Some(format!("jcode://github/callback?state={state}&{result}"))
}

pub(super) fn record_header(length: &mut Option<usize>, key: &str, val: &str) -> bool {
    match key {
        "content-length" => val
            .parse::<usize>()
            .is_ok_and(|n| n <= LIMIT && length.replace(n).is_none()),
        "transfer-encoding" | "upgrade" | "x-jcode-tenant-grant" | "x-jcode-admin-token" => false,
        _ => true,
    }
}

enum Reply<'a> {
    Json(&'a [u8]),
    Redirect(&'a str),
    Retry,
}

async fn respond(stream: &mut TcpStream, status: &str, reply: Reply<'_>) -> Result<()> {
    let (headers, body): (String, &[u8]) = match reply {
        Reply::Json(bytes) => ("Content-Type: application/json".into(), bytes),
        Reply::Redirect(location) => (format!("Location: {location}"), b""),
        Reply::Retry => (
            "Content-Type: text/html; charset=utf-8\r\nContent-Security-Policy: default-src 'none'; style-src 'sha256-JJxUUqqu9toLzEt4ey/6pkWNxcHvHZaP6dic8bRLf6U='; base-uri 'none'; frame-ancestors 'none'".into(),
            include_bytes!("github_oauth/retry.html"),
        ),
    };
    let head = format!(
        "HTTP/1.1 {status}\r\n{headers}\r\nCache-Control: no-store\r\nPragma: no-cache\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await?;
    Ok(())
}

pub(super) async fn bad_request(stream: &mut TcpStream) -> Result<()> {
    empty(stream, BAD).await
}

pub(super) async fn empty(stream: &mut TcpStream, status: &str) -> Result<()> {
    respond(stream, status, Reply::Json(b"{}")).await
}

pub(super) async fn serve(
    stream: &mut TcpStream,
    method: &str,
    path: &str,
    body: Vec<u8>,
    account: Option<SecretString>,
    verifier: Option<AccountVerifier>,
    broker: Option<Arc<Broker>>,
) -> Result<()> {
    let body = Zeroizing::new(body);
    let (route, query) = path.split_once('?').unwrap_or((path, ""));
    let browser_return = method == "GET" && route == CALLBACK;
    let (Some(broker), Some(verify)) = (broker, verifier) else {
        let reply = if browser_return {
            Reply::Retry
        } else {
            Reply::Json(b"{}")
        };
        return respond(stream, UNAVAILABLE, reply).await;
    };
    if browser_return {
        if body.is_empty()
            && let Some(location) = mobile_redirect(query)
        {
            return respond(stream, "302 Found", Reply::Redirect(&location)).await;
        }
        return respond(stream, BAD, Reply::Retry).await;
    }
    if method == "GET" && body.is_empty() && path == CONFIG {
        let json = serde_json::to_vec(&serde_json::json!({"client_id":broker.client_id}))?;
        return respond(stream, "200 OK", Reply::Json(&json)).await;
    }
    if method != "POST" || path != TOKEN {
        return bad_request(stream).await;
    }
    let Some(account) = account else {
        return respond(stream, UNAUTHORIZED, Reply::Json(b"{}")).await;
    };
    let Some(request) = Request::parse(&body, &broker.client_id) else {
        return bad_request(stream).await;
    };
    let Ok(_slot) = broker.slots.try_acquire() else {
        return respond(stream, UNAVAILABLE, Reply::Json(b"{}")).await;
    };
    if !matches!(
        verify(account.expose().to_owned()).await,
        Ok(TenantId::Remote(_))
    ) {
        return respond(stream, UNAUTHORIZED, Reply::Json(b"{}")).await;
    }
    match broker.exchange(request).await {
        Ok(grant) => respond(stream, "200 OK", Reply::Json(&grant)).await,
        Err(status) => respond(stream, status, Reply::Json(b"{}")).await,
    }
}
