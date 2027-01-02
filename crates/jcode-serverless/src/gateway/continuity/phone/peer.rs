//! One hop to an operator-enrolled Linux gateway on the same host. The
//! deployment pins each private listener, not a port supplied by a tenant
//! or a path read out of the checkpoint. Even a valid pin is usable only
//! by the process currently holding the authenticated session's lease.
use super::{Reply, Write, receipts};
use crate::TenantContext;
use crate::gateway::{
    GRANT_HEADER, LiveTurnProgress, MAX_BODY_BYTES, PROGRESS_FROM_HEADER, SERVING_MODEL_HEADER,
};
use anyhow::{Context, Result, ensure};
use std::fs;
use std::io::Read;
use std::net::Ipv4Addr;
use std::os::unix::fs::MetadataExt;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub(in crate::gateway) mod direct;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Peer {
    pid: u32,
    started: u64,
    port: u16,
    fd: u32,
    inode: u64,
}

#[derive(Clone, Default)]
pub(in crate::gateway) struct Peers(Arc<[Peer]>);

#[derive(Clone, Copy)]
enum ReadMode {
    NativeDisplay,
    DirectProgress { probe: bool },
    DirectResult { serving_model: bool },
}

impl Peers {
    pub(in crate::gateway) fn configured(value: Option<&str>, front: u16) -> Result<Self> {
        let Some(value) = value.filter(|v| !v.is_empty()) else {
            return Ok(Self::default());
        };
        let mut peers = Vec::<Peer>::new();
        for raw in value.split(',') {
            let fields: Vec<_> = raw.split(':').collect();
            ensure!(
                peers.len() < 64
                    && fields.len() == 5
                    && fields.iter().all(|s| !s.is_empty()
                        && !s.starts_with('0')
                        && s.bytes().all(|b| b.is_ascii_digit())),
                "invalid phone owner setting"
            );
            let peer = Peer {
                pid: fields[0].parse()?,
                started: fields[1].parse()?,
                port: fields[2].parse()?,
                fd: fields[3].parse()?,
                inode: fields[4].parse()?,
            };
            ensure!(
                peer.pid > 1
                    && peer.pid != std::process::id()
                    && peer.fd >= 3
                    && peer.port >= 1024
                    && ![front, 8788].contains(&peer.port)
                    && !peers
                        .iter()
                        .any(|p| p.pid == peer.pid || p.port == peer.port || p.inode == peer.inode),
                "invalid phone owner identity"
            );
            peers.push(peer);
        }
        Ok(Self(peers.into()))
    }

    async fn owner(&self, ctx: &TenantContext, session: &str) -> Option<Peer> {
        if self.0.is_empty() {
            return None;
        }
        let peers = self.clone();
        let store = ctx.store().clone();
        let path = format!("handoffs/{session}.lock");
        let lookup = tokio::task::spawn_blocking(move || -> Result<Option<Peer>> {
            let file = store.scoped_reader(path)?;
            let lease = file.metadata()?;
            let mut candidates = peers
                .0
                .iter()
                .copied()
                .filter(|p| p.current() && p.holds(&lease));
            let Some(peer) = candidates.next() else {
                return Ok(None);
            };
            Ok((candidates.next().is_none() && peer.current()).then_some(peer))
        })
        .await;
        // A failed probe is never proof of ownership. Do not connect or send
        // a grant unless we identified one current lease holder.
        match lookup {
            Ok(Ok(peer)) => peer,
            _ => None,
        }
    }

    async fn connect_owner(&self, ctx: &TenantContext, session: &str) -> Result<Option<TcpStream>> {
        let Some(peer) = self.owner(ctx, session).await else {
            return Ok(None);
        };
        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, peer.port)).await?;
        // A retired listener's port may already have been reused. Don't
        // even send a header until we have revalidated after connecting.
        Ok((self.owner(ctx, session).await == Some(peer)).then_some(stream))
    }

    /// Private, passive read of the exact owner's timeline. The marked phone
    /// /progress route is receipt-only. Never give the phone this connection,
    /// a raw response or a /result lookup (which would suppress handoff).
    pub(in crate::gateway::continuity) async fn display(
        &self,
        ctx: &TenantContext,
        session: &str,
        turn: &str,
        grant: &str,
    ) -> Result<Option<LiveTurnProgress>> {
        self.read_live(ctx, session, turn, grant, ReadMode::NativeDisplay)
            .await
    }

    // Always request a complete, bounded snapshot. A newer front can serve
    // older owners without assuming they understand its offsets or headers.
    async fn read_live(
        &self,
        ctx: &TenantContext,
        session: &str,
        turn: &str,
        grant: &str,
        mode: ReadMode,
    ) -> Result<Option<LiveTurnProgress>> {
        let native = matches!(mode, ReadMode::NativeDisplay);
        ensure!(
            (if native {
                super::native_id(session)
            } else {
                super::valid_mobile_id(session)
            }) && super::valid_id(turn)
                && grant.bytes().all(|b| b.is_ascii_graphic()),
            "invalid viewer"
        );
        let read = async {
            let Some(mut stream) = self.connect_owner(ctx, session).await? else {
                return Ok(None);
            };
            // /result tells the owner it can no longer deliver a handoff.
            // A passive read must never have that effect.
            let (action, extra) = match mode {
                ReadMode::DirectResult { serving_model } => (
                    "result",
                    serving_model.then_some((SERVING_MODEL_HEADER, "1")),
                ),
                ReadMode::DirectProgress { probe: true } => {
                    ("progress", Some((PROGRESS_FROM_HEADER, "probe")))
                }
                _ => ("progress", None),
            };
            let opt_in = match extra {
                Some((name, value)) => format!("{name}: {value}\r\n"),
                None => String::new(),
            };
            let header = format!(
                "GET /v1/sessions/{session}/turns/{turn}/{action} HTTP/1.1\r\n\
                Host: 127.0.0.1\r\n{GRANT_HEADER}: {grant}\r\nX-Jcode-Phone-Local: 1\r\n\
                {opt_in}Content-Length: 0\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(header.as_bytes()).await?;
            let mut bytes = Vec::new();
            stream
                .take((MAX_BODY_BYTES + 4097) as u64)
                .read_to_end(&mut bytes)
                .await?;
            tokio::task::spawn_blocking(move || {
                let (status, kind, body) = response_parts("GET", &bytes, MAX_BODY_BYTES)?;
                let result = matches!(mode, ReadMode::DirectResult { .. });
                if (result && status == "HTTP/1.1 200 OK")
                    || (!native && status == "HTTP/1.1 404 Not Found")
                {
                    // Terminal data comes only from the exact shared receipt.
                    return Ok(None);
                }
                let expected = if result {
                    "HTTP/1.1 202 Accepted"
                } else {
                    "HTTP/1.1 200 OK"
                };
                ensure!(
                    status == expected && kind == Some("Content-Type: application/json"),
                    "turn transitioning"
                );
                let progress: LiveTurnProgress = serde_json::from_slice(body)?;
                if matches!(mode, ReadMode::DirectProgress { probe: true }) {
                    // Legacy gateways can ignore a probe and return the full view.
                    return Ok(Some(LiveTurnProgress {
                        seq: progress.seq,
                        committed: progress.observed_work(),
                        ..Default::default()
                    }));
                }
                Ok(Some(progress))
            })
            .await?
        };
        tokio::time::timeout(Duration::from_secs(4), read).await?
    }

    /// Rolling compatibility with an owner that predates the Stop descriptor.
    /// None means no peer was selected and no request was sent. After a
    /// possible write there is no fallback, even if the reply was lost.
    pub(in crate::gateway) async fn cancel(
        &self,
        ctx: &TenantContext,
        session: &str,
        turn: &str,
        grant: &str,
    ) -> Option<bool> {
        let attempt = async {
            let Some(mut stream) = self.connect_owner(ctx, session).await? else {
                return Ok::<_, anyhow::Error>(None);
            };
            ensure!(
                crate::gateway::valid_session_id(session)
                    && crate::gateway::continuity::uuid(turn)
                    && grant.bytes().all(|b| b.is_ascii_graphic()),
                "invalid cancel"
            );
            let header = format!(
                "POST /v1/sessions/{session}/turns/{turn}/cancel HTTP/1.1\r\n\
                Host: 127.0.0.1\r\n{GRANT_HEADER}: {grant}\r\nX-Jcode-Phone-Local: 1\r\n\
                Content-Length: 0\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(header.as_bytes()).await?;
            let mut reply = Vec::new();
            stream.take(4096).read_to_end(&mut reply).await?;
            // The existing private endpoints have a fixed response format.
            Ok(Some(reply == b"HTTP/1.1 202 Accepted\r\nContent-Type: application/json\r\nContent-Length: 18\r\nConnection: close\r\n\r\n{\"cancelled\":true}"))
        };
        match tokio::time::timeout(Duration::from_secs(3), attempt).await {
            Ok(Ok(outcome)) => outcome,
            _ => Some(false),
        }
    }

    pub(super) async fn send(
        &self,
        ctx: &TenantContext,
        session: &str,
        turn: &str,
        grant: &str,
        message: Option<Write>,
    ) -> Reply {
        let attempt = async {
            let Some(mut stream) = self.connect_owner(ctx, session).await? else {
                return Ok(Reply::Missing);
            };
            exchange(&mut stream, session, turn, grant, message).await
        };
        match tokio::time::timeout(Duration::from_secs(4), attempt).await {
            Ok(Ok(reply)) => reply,
            _ => Reply::Unavailable,
        }
    }
}

// Compare stat to stat, not the device string in /proc/locks. On Btrfs a
// subvolume reports a different device number from the kernel's lock row.
// Read only enrolled processes, never a user-supplied pid or an open path
// from a symlink. A matching inode alone is not authority.
fn exclusive(info: &str, pid: u32, inode: u64) -> bool {
    info.lines().any(|line| {
        let Some(row) = line.strip_prefix("lock:") else {
            return false;
        };
        let mut fields = row.split_whitespace().skip(1);
        fields.next() == Some("FLOCK")
            && fields.next() == Some("ADVISORY")
            && fields.next() == Some("WRITE")
            && fields.next().is_some_and(|p| p.parse::<u32>() == Ok(pid))
            && fields
                .next()
                .and_then(|s| s.rsplit(':').next())
                .is_some_and(|n| n.parse::<u64>() == Ok(inode))
            && fields.eq(["0", "EOF"])
    })
}

impl Peer {
    fn holds(self, expected: &fs::Metadata) -> bool {
        let Ok(files) = fs::read_dir(format!("/proc/{}/fd", self.pid)) else {
            return false;
        };
        for entry in files.take(4096).flatten() {
            let same = || {
                fs::metadata(entry.path())
                    .is_ok_and(|m| m.dev() == expected.dev() && m.ino() == expected.ino())
            };
            if !same() {
                continue;
            }
            let path = format!(
                "/proc/{}/fdinfo/{}",
                self.pid,
                entry.file_name().to_string_lossy()
            );
            let mut info = String::new();
            if let Ok(file) = fs::File::open(path)
                && file.take(4096).read_to_string(&mut info).is_ok()
                && exclusive(&info, self.pid, expected.ino())
                && same()
            {
                return true;
            }
        }
        false
    }

    fn current(self) -> bool {
        let path = format!("/proc/{}", self.pid);
        let Ok(stat) = fs::read_to_string(format!("{path}/stat")) else {
            return false;
        };
        // Field 22 follows a parenthesized command that may contain spaces.
        let start = stat
            .rsplit_once(')')
            .and_then(|(_, s)| s.split_whitespace().nth(19));
        start.is_some_and(|s| s.parse::<u64>() == Ok(self.started))
            && fs::read_link(format!("{path}/fd/{}", self.fd)).is_ok_and(|p| {
                p.as_os_str() == std::ffi::OsStr::new(&format!("socket:[{}]", self.inode))
            })
    }
}

async fn exchange(
    stream: &mut TcpStream,
    session: &str,
    turn: &str,
    grant: &str,
    message: Option<Write>,
) -> Result<Reply> {
    let (method, action, body) = match &message {
        Some(Write::Interleave(message)) => ("POST", "interleave", serde_json::to_vec(message)?),
        Some(Write::Background(command)) => ("POST", "background", serde_json::to_vec(command)?),
        None => ("GET", "progress", Vec::new()),
    };
    ensure!(
        grant.bytes().all(|b| b.is_ascii_graphic()),
        "invalid grant header"
    );
    // Rebuild a one-hop request, never forward the account bearer, cookies,
    // arbitrary headers or redirects. Old owners ignore both view headers
    // and use their local registry. New owners return only user receipts.
    let view = if super::valid_mobile_id(session) {
        ""
    } else {
        "X-Jcode-Continuity-View: mobile\r\n"
    };
    let header = format!(
        "{method} /v1/sessions/{session}/turns/{turn}/{action} HTTP/1.1\r\n\
        Host: 127.0.0.1\r\n{GRANT_HEADER}: {grant}\r\nContent-Type: application/json\r\n\
        {view}X-Jcode-Phone-Local: 1\r\n\
        Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(&body).await?;
    let limit = if method == "GET" {
        MAX_BODY_BYTES
    } else {
        4096
    };
    let mut bytes = Vec::new();
    stream
        .take((limit + 4097) as u64)
        .read_to_end(&mut bytes)
        .await?;
    if let Some(Write::Background(command)) = message {
        let (status, kind, body) = response_parts(method, &bytes, limit)?;
        return Ok(match status {
            "HTTP/1.1 200 OK"
                if kind == Some("Content-Type: application/json")
                    && body == command.moved().as_bytes() =>
            {
                Reply::Moved(command)
            }
            "HTTP/1.1 409 Conflict" | "HTTP/1.1 404 Not Found" => Reply::Missing,
            _ => Reply::Unavailable,
        });
    }
    response(method, &bytes, limit)
}

// Only the gateway's small, fixed Connection: close response format. Don't
// pipe private progress, untrusted bodies or arbitrary HTTP back to Mobile.
fn response_parts<'a>(
    method: &str,
    bytes: &'a [u8],
    limit: usize,
) -> Result<(&'a str, Option<&'a str>, &'a [u8])> {
    let end = bytes
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .context("incomplete owner reply")?;
    let body = &bytes[end + 4..];
    ensure!(end <= 4096 && body.len() <= limit, "oversize owner reply");
    let mut lines = std::str::from_utf8(&bytes[..end])?.split("\r\n");
    let status = lines.next().context("missing owner reply")?;
    let kind = lines.next();
    let mut length = lines.next();
    if method == "GET" && length == Some("Cache-Control: no-store") {
        length = lines.next();
    }
    ensure!(
        length == Some(format!("Content-Length: {}", body.len()).as_str())
            && lines.next() == Some("Connection: close")
            && lines.next().is_none(),
        "invalid owner reply"
    );
    Ok((status, kind, body))
}

fn response(method: &str, bytes: &[u8], limit: usize) -> Result<Reply> {
    #[derive(serde::Deserialize)]
    struct Progress {
        seq: u64,
        #[serde(default)]
        events: Vec<Event>,
    }
    #[derive(serde::Deserialize)]
    struct Event {
        kind: String,
        display_role: Option<String>,
        #[serde(default)]
        client_ids: Vec<String>,
    }
    let (status, kind, body) = response_parts(method, bytes, limit)?;
    match (method, status) {
        ("GET", "HTTP/1.1 404 Not Found") | ("POST", "HTTP/1.1 409 Conflict") => Ok(Reply::Missing),
        ("POST", "HTTP/1.1 400 Bad Request") => Ok(Reply::Rejected),
        ("GET", "HTTP/1.1 200 OK") if kind == Some("Content-Type: application/json") => {
            let p: Progress = serde_json::from_slice(body)?;
            Ok(receipts(
                p.seq,
                p.events
                    .iter()
                    .filter(|e| {
                        e.kind == "interleaved" && e.display_role.as_deref() == Some("user")
                    })
                    .map(|e| &e.client_ids),
            ))
        }
        ("POST", "HTTP/1.1 202 Accepted")
            if kind == Some("Content-Type: application/json") && body == br#"{"queued":true}"# =>
        {
            Ok(Reply::Queued)
        }
        _ => Ok(Reply::Unavailable),
    }
}
