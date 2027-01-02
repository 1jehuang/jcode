//! Translate only the four Git smart HTTP operations. Never forward arbitrary
//! headers, non-Git responses, redirects, cookies or an unvalidated URL.
use super::*;
use anyhow::Context;
use tokio::time::timeout;

type Client<'a> = BufReader<&'a mut TcpStream>;
const GITHUB: &str = "https://github.com";
const LIMIT: Duration = Duration::from_secs(300);

struct Route {
    path: String,
    request: Option<String>,
    response: String,
}

impl Route {
    fn parse(method: &str, route: &str) -> Option<Self> {
        let (owner, rest) = route.split_once('/')?;
        let (repo, tail) = rest.split_once('/')?;
        let repo = repo.strip_suffix(".git").unwrap_or(repo);
        if !valid_login(owner)
            || !(1..=100).contains(&repo.len())
            || matches!(repo, "." | "..")
            || !repo
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return None;
        }
        let (service, advertisement) = match (method, tail) {
            ("GET", "info/refs?service=git-upload-pack") => ("git-upload-pack", true),
            ("GET", "info/refs?service=git-receive-pack") => ("git-receive-pack", true),
            ("POST", "git-upload-pack" | "git-receive-pack") => (tail, false),
            _ => return None,
        };
        let kind = if advertisement {
            "advertisement"
        } else {
            "result"
        };
        Some(Self {
            path: format!("/{owner}/{repo}.git/{tail}"),
            request: (!advertisement).then(|| format!("application/x-{service}-request")),
            response: format!("application/x-{service}-{kind}"),
        })
    }
}

#[derive(Default)]
struct Headers {
    ticket: Option<Uuid>,
    forwarded: Option<Ipv4Addr>,
    length: Option<usize>,
    content_type: Option<String>,
    gzip: bool,
    v2: bool,
    expect: bool,
}

impl Headers {
    async fn read(input: &mut Client<'_>) -> Result<Self> {
        let mut limited = input.take(16 * 1024);
        let mut h = Self::default();
        for _ in 0..MAX_HEADER_LINES {
            let mut line = String::new();
            limited.read_line(&mut line).await?;
            if line == "\r\n" {
                return Ok(h);
            }
            let (key, raw) = line
                .strip_suffix("\r\n")
                .and_then(|line| line.split_once(':'))
                .context("malformed Git header")?;
            let value = raw.trim();
            match key.to_ascii_lowercase().as_str() {
                "authorization" if h.ticket.is_none() => {
                    let ticket = value
                        .strip_prefix("Bearer ")
                        .and_then(|s| s.strip_prefix(TICKET))
                        .filter(|s| s.len() == 32)
                        .context("invalid Git ticket")?;
                    h.ticket = Some(Uuid::parse_str(ticket)?);
                }
                "x-forwarded-for" if h.forwarded.is_none() => {
                    // Caddy replaces client input. Reject chains, duplicate fields and non-IPv4.
                    h.forwarded = Some(value.parse()?);
                }
                "content-length" if h.length.is_none() => h.length = Some(value.parse()?),
                "content-type" if h.content_type.is_none() => {
                    h.content_type = Some(value.to_owned())
                }
                "git-protocol" if !h.v2 && value == "version=2" => h.v2 = true,
                "expect" if !h.expect && value.eq_ignore_ascii_case("100-continue") => {
                    h.expect = true
                }
                "content-encoding" if !h.gzip && value == "gzip" => h.gzip = true,
                "authorization" | "x-forwarded-for" | "content-length" | "content-type"
                | "content-encoding" | "git-protocol" | "transfer-encoding" | "expect"
                | GRANT_HEADER | ADMIN_TOKEN_HEADER => {
                    anyhow::bail!("duplicate or unsupported Git header")
                }
                _ => (),
            }
        }
        anyhow::bail!("too many Git headers")
    }
}

impl Relay {
    pub(in crate::gateway) async fn serve(
        &self,
        mut input: Client<'_>,
        method: &str,
        route: &str,
    ) -> Result<()> {
        let Some(route) = Route::parse(method, route) else {
            return respond(
                input.into_inner(),
                "404 Not Found",
                "text/plain",
                b"not a Git operation",
            )
            .await;
        };
        let Ok(Ok(h)) = timeout(REQUEST_READ_TIMEOUT, Headers::read(&mut input)).await else {
            return respond(
                input.into_inner(),
                "400 Bad Request",
                "text/plain",
                b"invalid Git headers or unsupported chunked push",
            )
            .await;
        };
        let source = workspace_access::guest_source(input.get_ref().peer_addr()?.ip(), h.forwarded);
        let Some(admission) = h.ticket.and_then(|id| self.admit(id, source)) else {
            return respond(
                input.into_inner(),
                "403 Forbidden",
                "text/plain",
                b"sandbox Git access expired or unavailable",
            )
            .await;
        };
        let length = h.length.unwrap_or(0);
        if length > MAX_BODY_BYTES {
            return respond(
                input.into_inner(),
                "413 Payload Too Large",
                "text/plain",
                b"Git push exceeds 32 MiB",
            )
            .await;
        }
        if h.content_type != route.request
            || (length > 0) != route.request.is_some()
            || h.gzip && !route.path.ends_with("/git-upload-pack")
        {
            return respond(
                input.into_inner(),
                "400 Bad Request",
                "text/plain",
                b"invalid Git request",
            )
            .await;
        }
        let Ok(_permit) = self.uploads.try_acquire() else {
            return respond(
                input.into_inner(),
                "429 Too Many Requests",
                "text/plain",
                b"Git relay busy",
            )
            .await;
        };
        if h.expect {
            input
                .get_mut()
                .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
                .await?;
        }
        let mut body = vec![0; length];
        if !matches!(
            timeout(body_read_timeout(length), input.read_exact(&mut body)).await,
            Ok(Ok(_))
        ) {
            return Ok(());
        }
        let stream = input.into_inner();
        let Ok(Ok(mut reply)) = timeout(LIMIT, self.forward(&route, &h, admission, body)).await
        else {
            return respond(
                stream,
                "502 Bad Gateway",
                "text/plain",
                b"GitHub did not confirm the operation. Check the remote before retrying.",
            )
            .await;
        };
        match reply.status().as_u16() {
            200 if reply.headers().get("content-type").is_some_and(|v| v.as_bytes() == route.response.as_bytes()) => (),
            401 | 403 | 404 => return respond(stream, "403 Forbidden", "text/plain", b"Check repository and organization access on GitHub, or reconnect in Jcode Mobile Settings > GitHub.").await,
            _ => return respond(stream, "502 Bad Gateway", "text/plain", b"Unexpected GitHub response. Check the remote before retrying.").await,
        }
        // Stream packs without buffering an entire repository. A failed read
        // closes the socket without the terminal chunk, never a false success.
        timeout(LIMIT, async {
            let head = format!("HTTP/1.1 200 OK\r\nContent-Type: {}\r\nCache-Control: no-store\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n", route.response);
            stream.write_all(head.as_bytes()).await?;
            let mut remaining = 1024 * 1024 * 1024usize;
            while let Some(chunk) = reply.chunk().await.map_err(|_| anyhow::anyhow!("Git pack response interrupted"))? {
                if chunk.is_empty() { continue; }
                remaining = remaining.checked_sub(chunk.len()).context("Git response exceeds pack limit")?;
                stream.write_all(format!("{:x}\r\n", chunk.len()).as_bytes()).await?;
                stream.write_all(&chunk).await?;
                stream.write_all(b"\r\n").await?;
            }
            stream.write_all(b"0\r\n\r\n").await?;
            Ok(())
        }).await.context("Git response transfer timed out")?
    }

    async fn forward(
        &self,
        route: &Route,
        h: &Headers,
        admission: Admission,
        body: Vec<u8>,
    ) -> Result<reqwest::Response> {
        let origin = GITHUB.to_owned();
        #[cfg(test)]
        let origin = self.upstream.map_or(origin, |a| format!("http://{a}"));
        let client = reqwest::Client::builder()
            .no_proxy()
            .https_only(origin == GITHUB)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(LIMIT)
            .user_agent("git/jcode-mobile")
            .build()
            .map_err(|_| anyhow::anyhow!("Git client unavailable"))?;
        let url = format!("{origin}{}", route.path);
        let mut request = match &route.request {
            None => client.get(url),
            Some(mime) => client.post(url).header("content-type", mime).body(body),
        };
        if h.gzip {
            request = request.header("content-encoding", "gzip");
        }
        if h.v2 {
            request = request.header("git-protocol", "version=2");
        }
        // Recheck after upload. Never hold a strong reference to the turn
        // across network I/O, and never include upstream errors in diagnostics.
        let access = {
            let commands = self
                .commands
                .lock()
                .map_err(|_| anyhow::anyhow!("Git command registry unavailable"))?;
            admission.access(&commands).context("Git access expired")?
        };
        let credentials = access.credentials().context("Git access unavailable")?;
        let request = request.basic_auth("x-access-token", Some(credentials.token.expose()));
        drop(access);
        request
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("Git operation unconfirmed"))
    }
}
